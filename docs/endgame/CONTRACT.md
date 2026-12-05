# The Logkeeper ↔ RTDB Contract (IDEAL §0)

2026-12-03, hard cutover to `IDEAL.md` §0 ("two collapses and three cuts").
There is no backward compatibility with earlier revisions: all format numbers
and wire tags are bumped and older encodings are refused.

- **Contract crate:** `logkeeper-contract` (every item at the root: `logkeeper_contract::X`)
- **History proofs crate:** `logkeeper-history` (`logkeeper_history`)
- **Key home crate:** `keyhome` (`keyhome::SegmentKeys`, lineage keys, keyrings, custody groups)
- **Implementation:** `logkeeper::Log` (reference: `logkeeper_testkit::MemoryLog`)

---

## 1. Design Partner Rulings (Binding)

The five rulings below govern the §0 API across Logkeeper and RTDB:

1. **Fork chain seed and cap filter.** A fork child's log starts a fresh chain at
   its genesis, seeded by `fork_chain(&parent, cap) = SHA-256("logkeeper/fork-chain/v1\0" ‖ parent.bytes() ‖ cap)`.
   The cap is only a read filter: there is no chain value at the cap, and
   inherited records are proved directly through the `parent` `Checkpoint` with
   `position <= cap`.
2. **`last_masking` on `Checkpoint`.** Every `Checkpoint` carries `last_masking`
   at `through`. A fork child's `masking_base` (and cold head `last_masking`) is
   `min(parent.last_masking, cap)`. Overstating `masking_base` only disables
   caches, so it is always safe.
3. **`Option<Checkpoint>` directly.** `seal` (`Next::Hot.checkpoint`),
   `Writer::reseal(Option<Checkpoint>)`, and segment handover take
   `Option<Checkpoint>` directly.
4. **Non-optional five-variant `RootBasis`.** Every root always carries a
   non-optional `RootBasis` whose variants are exactly:
   `Empty | Checkpoint | Fork | Reroot | Lost`. Nothing else exists.
5. **Declared loss (`Lost { durable, evidence }`).** `durable` is a
   `DurablePoint`: the newest `Checkpoint` of the database, or—if the database
   never flushed—its birth basis (`DurablePoint::Empty` for a created database,
   or `DurablePoint::Fork { parent, cap }` for a fork child). Declared loss is
   never refused for being unrooted.

TERM-v1 and API-v1 (2026-12-04, [API-v1.md](API-v1.md); built, unverified) add,
with the design partner's conditions:

- **Terminal seal.** `Ending::Terminal { expected_end, memo }` ends a head for
  good at exactly `expected_end` (`EndMismatch { actual }` otherwise). The memo
  is opaque to Logkeeper, at most 64 bytes (`MemoTooLarge { len }`), and holds
  ids, cuts and digests only, never names, labels or payloads, because the head
  outlives the data; its first byte is a memo version owned by RTDB.
- **`Lost.successor`** stays: `Ending::Lost { evidence, durable, successor }`,
  `EndCause::Lost { successor }`.
- **Signer.** The writer key signs with `ed25519-dalek` (zeroized on drop);
  verification stays on `ring`, and signatures are byte-identical.
- **Outcome.** A post-send `Fenced` while a member may hold the batch is
  `Unknown`, not `Fenced`: RTDB maps it to its keyed-retry path.
  `Refusal::Unreachable` is definite only when nothing was sent to any member.

---

## 2. Model

- **Database** `DbRef { cell, pool, db }` has one **head register** in object
  storage (`head/<pool>/<hh>/<db:032x>`), written only by compare-and-set
  (`If-None-Match: *` / `If-Match: <etag>`). Its value is `Versioned<Head>`.
  - **Version guarantee:** `create` writes `HeadVersion(1)`, `adopt(..., after)`
    writes `after + 1`, and every winning seal or annex CAS advances the
    version it replaces by one. Birth starts with an empty annex. All seals
    carry forward the annex of the version they replace.
  - **Database identity (`DbRef::same_database`):** a database is its
    `(cell, db)`; `pool` is placement, not identity (database ids are unique
    per cell and never reused, and the head register's location fixes the
    pool). Wherever a checkpoint is matched against the database it is a basis
    for (`Head::check_basis`/`RootBasis::check`, `adopt`, `seal`'s handover and
    durable checkpoints, `Predecessor::Checkpoint` and handover checkpoints in a
    genesis, history proofs), only `cell` and `db` must match, so a pool move
    adopts the old pool's `Checkpoint` as the new pool's basis. A checkpoint's
    own evidence stays exact: `genesis.db == checkpoint.db` (full `DbRef`, pool
    included), as is a trim or drop coverage against its segment
    (`coverage.db == *segment.db()`).
  - `Head::Hot { segment, writer, genesis }`: awake; one segment, one writer.
  - `Head::Cold { root, through, chain, basis, last_masking }`: parked; no
    keeper holds records. `basis: RootBasis` is non-optional.
  - `Head::End { end, root, chain, basis, cause, last_masking }`:
    ended. `cause` is `EndCause::Moved`, `EndCause::Lost` or
    `EndCause::Terminal` or `EndCause::Split`. The cause is `Lost` exactly when `basis` is `RootBasis::Lost`.
- **Segment** has a fixed writer key digest (`writer`), a fresh Ed25519
  `segment_key`, a fresh 256-bit data key `K_S` stored in the key home, and
  `MEMBERS = 3` keepers across three distinct zones (`QUORUM = 2`).
  - `SegmentGenesis` carries `format = LOG_FORMAT (20)`, `db`, `feed_key`, `writer`,
    `writer_node`, `segment_key`, `base` (`E + 1`), `predecessor`, `members`,
    `masking_base`, and `nonce`.
  - `SegmentHeader` is the fixed-size commitment to every field of
    `SegmentGenesis`, replacing `predecessor` with `predecessor_digest = SHA-256(predecessor.bytes())`.
  - `SegmentGenesis::id() == SegmentHeader::id()`: first 16 bytes of
    `SHA-256("logkeeper/segment/v21\0" ‖ SegmentHeader::bytes())`.
  - `Predecessor` is one of:
    - `Empty`: first segment woken from `Cold { basis: Empty }`.
    - `Checkpoint(Box<Checkpoint>)`: woken from `Cold { basis: Checkpoint(cp) }`.
    - `Root { digest, through, chain, basis }`: woken from `Cold` whose basis is
      `Fork`, `Reroot`, or `Lost`.
    - `Segment { id, base, end, members, chain, seal, fence, checkpoint: Option<Box<Checkpoint>> }`:
      continuing a fenced segment with `base = end + 1` and optional handover
      checkpoint.
- **Lifecycle authority:** `seal(db, expected, next)` fences a quorum of the
  current Hot segment (recovering `E`), prepares `next` (creating `K_S` in the
  key home in parallel with keeper genesis for `Next::Hot`), and performs the
  head CAS from `expected`. A writer installs and appends to a segment only
  after observing its own CAS win.
- **Annex:** `set_annex(db, expected, annex)` replaces at most `MAX_HEAD_ANNEX`
  opaque host-owned bytes on Hot or Cold while preserving the head state.
  An annex CAS never produces a lifecycle event. See [Head annex](HEADS-v1.md#head-annex).
- **Identity (IDEAL L7):** a peer is exactly the `{cell, pool, node}` its
  CA-issued certificate names (`urn:logkeeper:cell`, `pool`, `node` URI
  SANs). A certificate names who is speaking, never what it may do: there is
  no role SAN, and a leftover `urn:logkeeper:role:` SAN is ignored.
  - **Keepers** are the reserved pool `keepers`; `control` is reserved too.
    Neither names a database, so no segment is ever in their scope.
  - **Writer and reader requests** reach a keeper only from a certificate of
    the keeper's own cell; any other cell's connection is closed. Each request
    is then authorized by the segment: its writer key, or a caller whose pool
    is the segment's pool (`NotInScope` otherwise). The writer key counts
    only under a certificate of the segment's own cell and pool: the right
    key under another cell's or pool's certificate is refused `NotInScope`.
  - **Keeper-only requests:** the keeper wire has none (repair is the
    fencing writer's, and fence replies are signed in the keeper's own
    reply), and no admin surface, so neither `keepers` nor `control` is
    granted anything on it.
  - **Signatures:** a fence reply (`SignKind::Fenced`) counts only under a
    `keepers`-pool certificate naming that keeper; a node attestation
    (`SignKind::Attestation`) only under a certificate of the database's
    `{cell, pool}` naming that node; a witness answer (`SignKind::Witness`)
    only under a `keepers`-pool certificate naming that keeper.
  - **Witness:** a keeper answers `Witness { cell, nonce }` only to a caller
    of its own cell naming its own cell (any pool, `control` included), else
    `NotInScope`. It reads no segment and writes no segment event. Its
    signed time never goes backwards: it keeps the last `at_us` it signed
    (in memory and in a small file it syncs before replying, so a restart
    cannot regress) and signs `max(now, last)`. If its clock is more than
    `MAX_WITNESS_STEP` (10 minutes) past `last`, beyond the monotonic time
    since its last signature, it refuses `SegRefusal::Unavailable` and logs, rather than
    sign a wild time. So one bad clock can neither drag a quorum's `lo`
    back nor push its `hi` out (`rules::witness_time`, Verus-verified).
    A keeper's first signature after a restart is bounded below by `last`
    only, since its downtime is unknown.
  - **Witness inliers:** so a keeper that signed one far-future time after
    a restart (and, monotone, keeps signing it) cannot hold `hi` out and
    refuse every before-`T` claim it answers in forever, a witness drops the
    answers more than `MAX_WITNESS_STEP` above the lower median of the
    answers' times before computing `lo` and `hi` (`Witnessed::inliers`,
    `rules::witness_inliers`, Verus-verified: no kept answer exceeds
    `median + MAX_WITNESS_STEP`, and the least time is always kept, so `lo`
    is unchanged). The kept answers must still span `QUORUM` zones, else
    `Unreachable`. Every signed answer, dropped ones included, stays in
    `Witnessed::answers`; `Witnessed::check` recomputes the drop. The drop
    bounds a stuck minority only: a stuck majority is the median. A keeper
    whose persisted `last` is more than `MAX_WITNESS_STEP` ahead of its own
    wall clock logs an incident and exports it
    (`logkeeper_witness_ahead_seconds`, `logkeeper_witness_stuck`; alert
    `LogkeeperWitnessStuckAhead`).

---

## 3. Per-Segment Data Keys (`IDEAL.md` §0.1)

Daily epoch keys, `EpochCache`, `DayManifest`, `TrimFloors`, `FloorSeal`,
`TrimSeal`, `forget_admitted`, `seal_floor`, `oldest_epoch_held`, `retire/`,
`logkeeper retire`, clock-skew rules, and keeper key-home access are **deleted**.

- **Key home interface (`logkeeper_contract::SegmentKeys`):**
  ```rust
  pub const L_KEY: Duration = Duration::from_secs(30);

  pub trait SegmentKeys: Send + Sync {
      fn create<'a>(&'a self, db: &'a DbRef, segment: SegmentId, expected: HeadVersion,
          key: &'a Key32) -> BoxFuture<'a, Result<(), SegmentKeyError>>;
      fn get<'a>(&'a self, db: &'a DbRef, segment: SegmentId)
          -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>>;
      fn delete<'a>(&'a self, db: &'a DbRef, segment: SegmentId)
          -> BoxFuture<'a, Result<(), SegmentKeyError>>;
      // The live keys of `db`, by listing `keys/<domain>/db/<db>/seg/` only.
      fn list<'a>(&'a self, db: &'a DbRef)
          -> BoxFuture<'a, Result<Vec<ListedSegmentKey>, SegmentKeyError>>;
  }
  ```
- **Production implementation (`keyhome::SegmentKeys`):**
  - Stores `K_S` create-only at `keys/<domain>/db/<db:032x>/seg/<segment:032x>`
    (SCALE-v1 S4), recording the head version its CAS expects (KS-ORPHAN-v1),
    wrapped with AES-256-GCM (AAD binding `(pool, db, segment, expected)`) under
    a per-pool KEK at `keys/<domain>/kek/<pool>`.
  - The pool KEK is wrapped via KMS once and cached per node: **zero KMS calls
    per segment**.
  - Readers (`read`, `feed`, recovery) fetch `K_S` and cache it for at most
    `L_key` (30 s) on the monotonic lease clock.
  - Deletion tombstones `keys/<domain>/db/<db:032x>/seg/<segment:032x>` in both key-home
    buckets and evicts local caches; subsequent `get` calls refuse
    `SegmentKeyError::Punctured` (`Refusal::Punctured`) once any cached `K_S`
    expires after `L_KEY`.
- **Encryption inside `Log`:**
  - At genesis (`prepare`), `Log` generates `K_S = Key32::random()` and writes
    it create-if-absent via `SegmentKeys::create` **before** the Hot CAS (in
    parallel with keeper `Genesis` RPCs); the CAS is never attempted unless
    `K_S` creation succeeded. After a failed or ambiguous CAS, `K_S` is
    **never** deleted by the genesis path; orphaned `K_S` below an installed
    segment and outside its head chain are deleted only after a later winning
    CAS (`drop_orphans` / `drop_orphan_key`).
  - On `append`, `Log` seals every record payload under `K_S` with AES-256-GCM
    (`ring`) and a fresh random 96-bit nonce (`seal_record_payload`, sealed
    format `masking u8 || nonce || ct || tag`), binding `(segment, position,
    masking)` in `payload_aad` (`"logkeeper/payload/v2\0" ‖ segment u128 ‖
    position u64 ‖ masking u8`) as well.
  - **Masking bit, single source on the log:** a sealed `Record`'s `masking`
    must equal `bytes[0]` (`Record::sealed`, `Record::masking_matches_sealed`).
    Keepers refuse a mismatch on `Append` and `Repair` (`Malformed`; flipping
    the byte too breaks the chain under the writer's seal: `Forged`), so a
    malicious in-scope repairer cannot corrupt a lagging keeper's
    `last_masking` (K4). Readers refuse it on open (`Corrupted`);
    `InclusionProof` refuses it (`ProofError::Masking`). The segment wire,
    WAL and proofs encode a record as its sealed bytes alone.
  - **Keepers store ciphertext only**, never see plaintext, and need no keys or
    key-home IAM permissions.
  - **Leaf and chain digests:** `leaf_digest(record)` is `ciphertext_leaf(&record.bytes)` —
    plain `SHA-256(sealed)` over the sealed record bytes (`masking u8 || nonce ||
    ct || tag`), so the leaf binds the masking bit without `K_S`.
    Because each append uses a random nonce, `Appended.chain` and `Page.chain`
    return the exact ciphertext chain digest for callers (roots, checkpoints,
    proofs).
- **Segment rolling (`D_seg` and `2^30` encryptions):**
  - `LogConfig.segment_lifetime` defaults to `D_SEG = 24 h`, and
    `LogConfig.max_segment_records` defaults to `MAX_SEGMENT_RECORDS = 1 << 30`
    (AES-256-GCM 96-bit random-nonce safety bound).
  - The bound counts **encryptions** performed under `K_S`, including retried
    and unacknowledged appends — not just accepted positions.
  - Once `D_seg` elapses OR `max_segment_records` encryptions have occurred
    under `K_S` (`roll_due`), `Writer::needs_reseal()` becomes `true` and
    `append` refuses `Definite(Expired)` (including any batch that would push
    encryptions under `K_S` past `max_segment_records`). The writer calls
    `Writer::reseal(checkpoint)` to roll onto a new segment with a fresh `K_S`.
  - `Expired`: nothing of this batch was appended; retry on a new segment at
    the same position. `append` returns it only when it sent nothing (the
    `roll_due` check, or a writer already marked expired) or when every member
    definitely refused the batch. If any member accepted it, or never answered,
    without a quorum, the outcome is unknown and `append` returns
    `Unknown(Append)`: the writer reseals, and the recovered `E` tells whether
    the batch landed (API-v1 §5.2, §5.3).
- **Guarded drop:**
  - May be invoked by the successor writer, the parker, or the drop timer, each
    holding the covering `Checkpoint`.
  - `drop_segment(segment, coverage: &Checkpoint)` verifies `coverage` via
    `Checkpoint::verify` for `segment.db()`, confirms `segment` is fenced and
    not the active head, and requires `coverage.through >= E(S)`. Otherwise it
    refuses (`NotFenced`, `Needed`, `InvalidBasis`, `InvalidFence`,
    `RootUnavailable`) and leaves `K_S` untouched.
  - **Fail-closed:** once admitted, `drop_segment` **deletes `K_S` first**; if
    deleting `K_S` fails, the segment is not reported dropped, keeper bytes are
    not dropped, and the drop retries. Only after `K_S` is deleted does it ask
    keepers to drop their ciphertext bytes.

---

## 4. One `Checkpoint` and Five `RootBasis` Variants (`IDEAL.md` §0.2)

Everything that attests "history of `db` through `through` is durable in root
`root`" is a single `Checkpoint`:

```rust
pub struct Checkpoint {
    pub db: DbRef,
    pub through: Lsn,
    pub chain: Digest32,
    pub root: Digest32,        // root_digest(root_ref_bytes)
    pub last_masking: Lsn,     // Ruling 2: history's last_masking at through
    pub evidence: CheckpointEvidence,
}

pub enum CheckpointEvidence {
    /// Flush root of a Hot segment: writer's ordinary SignKind::Batch seal at
    /// `through` with `commit >= through`.
    Committed {
        genesis: SegmentHeader,
        batch_seal: BatchSeal,
    },
    /// Parked or ended segment: quorum FenceCertificate whose max accepted
    /// `E == through` exactly and chain equals `chain`.
    Sealed {
        genesis: SegmentHeader,
        fence_certificate: FenceCertificate,
    },
}
```

### Single verification rule: `Checkpoint::verify(verifier, fetch)`

Returns `Result<FetchedRoot, CheckpointError>` (with `impl From<CheckpointError> for Refusal`):

1. Checks `genesis.well_formed()`, `genesis.db == self.db` (`WrongDb`; the
   full `DbRef`, pool included: the evidence is about the segment's own scope), and
   `genesis.masking_base <= self.last_masking <= self.through` (`Malformed`).
2. Checks cryptographic evidence:
   - `Committed`: `genesis.base <= through` (`Malformed`),
     `batch_seal` verifies under `genesis.segment_key` with
     `SignKind::Batch` (`BadSignature`, never `SignKind::Checkpoint`),
     `batch_seal.last == through` and `batch_seal.chain == chain`
     (`SealMismatch`), and `batch_seal.commit >= through` (`Uncommitted`).
   - `Sealed`: quorum `fence_certificate` verifies against `verifier` (cell CA)
     and admits `(through, chain)` on `genesis` **only when max accepted
     `E == through` exactly** (`BadQuorum` otherwise).
3. Fetches `self.root` through `fetch: &dyn RootFetch` (`RootUnavailable` if
   absent) and checks `fetched.db == self.db`,
   `root_digest(&fetched.bytes) == self.root`, `fetched.through == self.through`,
   and `fetched.chain == self.chain` (`RootMismatch` on mismatch).

Keepers at genesis time have no object-store access and run
`Checkpoint::verify_evidence(verifier) -> Result<(), CheckpointError>` (steps 1–2).

### The five `RootBasis` variants (Rulings 4 & 5)

```rust
pub enum DurablePoint {
    Empty,
    Fork { parent: Box<Checkpoint>, cap: Lsn },
    Checkpoint(Box<Checkpoint>),
}

pub enum RootBasis {
    Empty,
    Checkpoint(Box<Checkpoint>),
    Fork { parent: Box<Checkpoint>, cap: Lsn },
    Reroot { prev: Box<Checkpoint>, leaves: Vec<Digest32> },
    Lost { durable: DurablePoint, evidence: LossEvidence },
}
```

- `Empty`: `create` only (`through == 0`, `chain == EMPTY_CHAIN`, `last_masking == 0`).
- `Checkpoint(cp)`: parked or ended head backed by one verified `Checkpoint`.
- `Fork { parent, cap }`: `cap <= parent.through`, `through == cap`,
  `chain == fork_chain(&parent, cap)` (Ruling 1),
  `last_masking == parent.last_masking.min(cap)` (Ruling 2), and `parent` passes
  `Checkpoint::verify`.
- `Reroot { prev, leaves }`: cold-to-cold re-root folding `>= 1` leaf digest
  onto `prev` (`through == prev.through + leaves.len()`,
  `chain == chain_fold_leaves(prev.chain, &leaves)`). Repeated cold re-roots
  append onto the same `prev` checkpoint with zero nesting.
- `Lost { durable, evidence }`: declared loss (`Head::End { cause: EndCause::Lost { .. }, .. }`, Ruling 5).
  `evidence` must name a quorum of distinct lost keepers; `durable` is the
  newest `Checkpoint` or birth basis (`Empty` / `Fork`).

---

## 5. Operations (role traits, API-v1)

The interface is five object-safe traits (API-v1 §2.2; `logkeeper::Log` and `logkeeper_testkit::MemoryLog`
implement `Heads`, `HeadReads`, `SegmentReads`, `Maintenance` and `Clock`; `seal(Next::Hot)` returns their `Writer`). The root
store (`Arc<dyn RootFetch>`) is a constructor argument (`Log::new(.., roots)`, `NodeConfig::connect(roots)`,
`MemoryLog::handle(.., roots)`); `NoRoots` fails closed (`RootUnavailable`). Reads return
`ReadResult<T> = Result<T, Refusal>`; writes return `WriteResult<T> = Result<T, WriteError>`, where
`WriteError = Definite(Refusal) | Unknown(Unknown { cause: Append | Register | Keepers })`. `Definite` means
nothing the call was asked to change changed; `Refusal::Unreachable` is definite only when nothing was sent to
any member. API-v1 §5 classifies every refusal and gives the replay rule after `Unknown`.

| Role | Call | Who | Contract |
| --- | --- | --- | --- |
| `HeadReads` | `head(db)` | in scope | Strongly consistent register GET. Never cached. |
| `Heads` | `create(db, root)` | in scope | Create-only `Cold { root, through: 0, chain: EMPTY_CHAIN, basis: Empty, last_masking: 0 }` at `HeadVersion(1)`. |
| `Heads` | `adopt(db, root, through, chain, basis, last_masking, after)` | in scope | Create-only `Cold` at `after + 1` (pool move or fork). Checks `Head::check_basis` including `Checkpoint::verify` via the log's `RootFetch`; the basis checkpoint must name the same database (`cp.db.same_database(db)`: same cell and id, any pool), so a pool move adopts the old pool's checkpoint. |
| `Heads` | `seal(db, expected, next) -> Sealed` | in scope | `logkeeper_law::transition` decides (API-v1 §3, §4.1); refusals that need no `E` come before any fence. `Next::Hot { checkpoint }`: fences Hot (if any), creates `K_S` in parallel with keeper genesis, CASes the head and returns `Sealed::Hot { head, writer }`, the only `Writer` of the new segment (the writer is always the sealer). `Next::Park` (Hot→Cold at exactly `E`) builds `RootBasis::Checkpoint(Sealed)`; `Next::Reroot` (Cold→Cold, at least one leaf) builds `RootBasis::Reroot`. `Next::End(Ending)`: `Moved { to, checkpoint }` (from Hot with a checkpoint exact at `E`, from Cold with none), `Lost { evidence, durable, successor }` (only from Hot when the fence reaches no quorum, else `NotLost`; `durable` or the birth basis, Ruling 5), `Terminal { expected_end, memo }` (TERM-v1: exact at `E` or the cold `through`, else `EndMismatch { actual }`; memo at most 64 bytes, else `MemoTooLarge { len }`). `Split { successors, expected_end }` seals the same exact cut with bounded ordered successor metadata ([Split ending](HEADS-v1.md#split-ending)). Every seal of an `End` head is `Ended { current }`. |
| `Writer` | `append(at, records)` | the writer | Seals payloads under `K_S` (random nonce), sends ciphertext to a quorum, returns `Appended { end, chain, witnessed }`. Definite only if nothing was sent (`Gap`, `TooLarge`, roll due: `Expired`, broken or degraded: `Fenced`/`Expired`/`Unreachable`) or every member refused it (`Fenced`, else `Expired`); otherwise `Unknown(Append)`, a post-send `Fenced` with a member that may hold the batch included: reseal, and the batch landed iff the recovered `E >= last`. |
| `Writer` | `checkpoint(through, root, last_masking)` | the writer | Returns `Checkpoint` for `through`. In the writer's segment (`through >= base`): `Committed`, the writer's `SignKind::Batch` `BatchSeal` at committed batch end `through` (`NotFound` if not a batch end, `Uncommitted { commit }` if not committed). In a sealed predecessor `P` of the writer's own chain (`Predecessor::Segment` links, at most 64; `P.base <= through <= E(P)`, else `NotFound`): at `through == E(P)`, `Sealed` with the link's quorum fence certificate; below `E(P)`, `Committed` with `P`'s writer seal (`commit = E(P)`) at a batch end of `P`, only if this process wrote `P` (self-seal / roll), else `Needed { through: E(P) }`. `last_masking` outside `[masking_base, through]` of the named segment is `InvalidBasis`. Verified by the unchanged `Checkpoint::verify` (SPEC §3.3). |
| `Writer` | `committed_seal(through)` | the writer | Returns the `BatchSeal` `checkpoint` would put in `Committed` evidence for batch end `through` of the writer's segment: signed by the segment's writer key (`SignKind::Batch`), `last = through`, chain at `through`, `commit >= through`. `NotFound` if not a batch end, `Uncommitted { commit }` until committed. No keeper call. The caller keeps it with a pending cut; after a roll or failover any writer builds the cut's checkpoint with `Checkpoint::committed_from(P's header, through, seal.chain, root, last_masking, seal)`, which `Checkpoint::verify` accepts unchanged (SPEC §3.3). |
| `Writer` | `committed_seal_holding(at)` | the writer | HEADS-v1 H8: a fresh writer seal of the batch holding `at` (`previous_last < at <= last`), in the writer's segment (`commit` = the writer's; `Uncommitted { commit }` below `last`) or in a self-sealed predecessor (`commit = E(P)`); `Needed { through: E(P) }` in a predecessor this process did not write; `NotFound` otherwise. No keeper call. |
| `Writer` | `needs_reseal()` | the writer | True if broken, degraded, `D_seg` elapsed, or `max_segment_records` encryptions reached. |
| `Writer` | `reseal(self, checkpoint: Option<Checkpoint>)` | the writer | Self-seal / `D_seg` / `2^30` roll (Ruling 3), consuming the writer and returning the new one. A failure returns `ResealFailed { error, writer }`, with the old writer only if nothing was fenced yet; an `End` head is `Ended { current }` with no writer. |
| `SegmentReads` | `query(segment)` | in scope | Queries all 3 members and returns as soon as a quorum answers; if ANY responder in that quorum is fenced (including 1 fenced + 1 unfenced), returns `fenced: true` at once without waiting for the third. |
| `HeadReads` | `fresh(db)` | in scope | Single reader rule (§6). An `End` head is `Fresh::Settled` at `end`. |
| `SegmentReads` | `read(segment, from, max)` | in scope | Reads committed ciphertext from keepers, verifies batch seals, fetches `K_S` (cached `<= L_key`), opens payloads, returns `Page { records, committed, sealed, chain }`; the final segment of a terminal end answers `committed = end`, never above it. Returns `Trimmed { base }` if `from < base`, or `Punctured` if `K_S` was deleted. |
| `SegmentReads` | `predecessor(segment)`, `genesis(id, members)` | in scope | Walks older segments. |
| `SegmentReads` | `latest_seal(segment)` | in scope | HEADS-v1 H3: one query round; the verified writer seal with the highest `last` at or below the quorum's committed position (`Query::commit`), from the responders' tip and signed seals; `None` for an empty segment; `Unreachable` if the quorum carries no verifying seal there yet. Never fences or seals. |
| `SegmentReads` | `seals_after(segment, after, max)` | in scope | HEADS-v1 H4: the seals of batches ending in `(after, committed]`, ascending, at most `max`, from one keeper read; each verified, its chain checked against the records, consecutive seals linked (`previous_last`, `previous`), else `Corrupted`; `Trimmed { base }` below a keeper's base; `Punctured` once dropped. |
| `SegmentReads` | `seal_holding(segment, at)` | in scope | HEADS-v1 H9: the writer's stored seal of the batch holding `at` (`<= committed`), checked as `seals_after`'s; `Trimmed { base }`, `Punctured` once dropped, `NotFound` outside `[base, committed]`. Its `commit` field may be below `last`. |
| `HeadReads` | `heads(dbs)` | in scope | HEADS-v1 H5: default method, `head` of each database, at most `HEADS_CONCURRENCY` (32) at once, answers in input order. |
| `HeadReads` | `feed(db, from, max)` | in scope | Change feed (`Feed::Records` or `Feed::History { through }`); a terminal end from Hot walks down from its final segment. |
| `Maintenance` | `fence(segment)` | in scope | Fences a quorum, recovers and re-replicates `E`, returns `FenceCertificate`; no quorum after sending is `Unknown(Keepers)` (idempotent: retry). |
| `Maintenance` | `trim(segment, coverage: &Checkpoint)` | the segment's writer node | Verifies `coverage` (`coverage.db == *segment.db()`, `Checkpoint::verify`) and reclaims the covered prefix on keepers, advancing their lowest retained position `base` up to `min(coverage.through, accepted) + 1`. A batch-end seal above the newest checkpoint stays readable until a checkpoint covers it: keepers store the writer's seal of every batch end they hold (`read` returns those in range) and drop one only on a trim through it or a drop of the segment, both of which need a covering checkpoint; keeper expiry touches only empty, never-appended segments. Such a stored seal proves the chain at its batch end but carries `commit < last` (it is signed before its batch is acknowledged), so it is not `Committed` checkpoint evidence on its own; capture `committed_seal` at cut time instead. |
| `Maintenance` | `drop_segment(segment, coverage: &Checkpoint)` | successor writer / parker / drop timer | Verifies `coverage` (`through >= E(S)`), confirms fenced & non-active, deletes `K_S` first (fails closed on delete error, `Unknown(Keepers)` once sent), then asks keepers to drop bytes. The only disposal: a terminal seal disposes of nothing (TERM-v1); a rootless terminal end's `NO_ROOT` checkpoint is re-wrapped with a root flushed at `E` to cover the drop. |
| `Clock` | `witness(scope, nonce)` | any pool of `scope.cell` | Keeper-witnessed wall time with no write, no database and no segment: one round to every keeper the hints list. Each answer is a `SignedWitness { keeper, zone, at_us, signature }` over `cell ‖ keeper ‖ zone ‖ at_us ‖ nonce` (`SignKind::Witness`), its `at_us` monotone per keeper (a keeper whose clock jumped more than `MAX_WITNESS_STEP` ahead refuses, §2); one that does not verify, or names another keeper or zone than listed, is dropped. Answers more than `MAX_WITNESS_STEP` above the lower median of the answers' times are dropped (§2, `Witnessed::inliers`). Returns `Witnessed { time: TimeWitness { lo = min, hi = max, acks } over the kept answers, answers (all, dropped ones included) }` once the kept answers span `QUORUM` distinct zones, else `Unreachable`; `NotInScope` if the keepers refuse the caller's cell. A verifier replays the check with `Witnessed::check(cell, nonce, verifier)`: distinct keepers, every signature for its own `nonce` (a replay under another nonce or cell fails, `Corrupted`), the drop recomputed and the kept answers spanning `QUORUM` zones (`Unreachable`), `time` recomputed. |

---

## 6. Three Cuts (`IDEAL.md` §0.3)

1. **One reader rule:** a fresh read (`Log::fresh`) answers only from a
   response, received after it was invoked, from an all-unfenced quorum showing
   `commit >= target` (or a settled `Cold`/`End` head from a strongly consistent
   register GET). Writer self-seal is hygiene only, never a second reader rule.
2. **One signing operation:** `sign(kind: SignKind, bytes)` with closed
   `SignKind`:
   - `SignKind::Batch` → `"logkeeper/batch/v3\0"` (segment writer key; batch/v3 payload
     `segment ‖ last ‖ previous_last ‖ previous ‖ chain ‖ plain_root ‖ commit`)
   - `SignKind::Checkpoint` → `"logkeeper/checkpoint/v1\0"` (segment writer key)
   - `SignKind::Fenced` → `"logkeeper/fenced/v1\0"` (keeper CA identity key)
   - `SignKind::Attestation` → `"logkeeper/attestation/v1\0"` (node CA identity key)
   - `SignKind::Witness` → `"logkeeper/witness/v1\0"` (keeper CA identity key)

   Two keys exist: the ephemeral per-segment Ed25519 `segment_key`, and the
   node/keeper CA-bound mTLS identity key.
3. **Vocabulary (§12):** `journal`, `holder`, `incarnation`, `tenure`,
   `Announce`, `stamp`, `custody` (except custody groups), and `steward` are
   removed in favor of `log`, `writer`, `database id`, `segment`, `Publish`,
   `witness`, and custody-group names.

---

## 7. History Proofs (`logkeeper_history`)

- `InclusionProof::verify_with(&db, &head, verifier, roots, min_position)` (`PROOF_TAG = "logkeeper/proof/v16\0"`):
  - Refuses a record whose `masking` is not its sealed bytes' leading byte
    (`ProofError::Masking`); the leaf then binds the bit.
  - Verifies the record's ciphertext leaf digest and `BatchSeal` (`SignKind::Batch`) under `segment.segment_key`.
  - Refuses any `position < min_position` with `ProofError::HistoryWindow`.
  - **Own records (`segment.db.same_database(db)`, any pool):** anchors on the newest verified
    `Checkpoint` reachable from `head` (for `Anchor::Root`) or a segment along
    the predecessor walk (for `Anchor::Segment`), extending the ciphertext chain
    to `(through, chain)`.
  - **Inherited records (another cell or database id, Ruling 1).** The verified start can
    carry a fork directly. Each later fork boundary is reached by consuming at least one
    full `SegmentGenesis` from `walk`, starting at the verified checkpoint's segment ID
    and following authenticated predecessors. A missing or mismatched entry returns
    `Unreachable`. Ordinary and declared-loss fork boundaries both check `position <= cap`
    (`BeyondEnd` above cap) and verify the parent `Checkpoint` (`ForkParent` for a parent
    root mismatch). The record's chain must reach the ancestor checkpoint.
  - **Verification budget.** With `W = walk.len()` and `S = steps.len()` from the proof's
    encoding, each at most `MAX_PROOF_ITEMS`, the verifier allows `2 + 2W + S` calls to
    `RootFetch::fetch_root`. This gives two credits for the initial anchor and a direct
    parent, two per length-prefixed walk entry, and one per encoded chain step. The
    call count grows at most linearly with encoded proof size. An attempted fetch
    beyond that budget returns `RootFetchBudget` without calling the root source.

---

## 8. Format & Wire Versions (Hard Cutover)

| Artifact | New Tag / Version | Older Refused |
| --- | --- | --- |
| `SegmentGenesis.format` | `LOG_FORMAT = 20` | `<= 19` |
| `BatchSeal` | `last ‖ previous_last ‖ previous ‖ chain ‖ plain_root ‖ commit ‖ signature`, `BATCH_SEAL_BYTES = 184`, signed under `"logkeeper/batch/v3\0"` (HEADS-v1) | 152-byte `batch/v2`; 112-byte `batch/v1` |
| Sealed record / payload AAD | `masking u8 ‖ nonce ‖ ct ‖ tag`, `"logkeeper/payload/v2\0"` | `nonce ‖ ct ‖ tag`, `v1` |
| `SegmentId` hash tag | `"logkeeper/segment/v21\0"` | `<= v20` |
| `HeadRecord` tag | `"logkeeper/head/v20\0"` | `<= v19` |
| `InclusionProof` tag | `"logkeeper/proof/v19\0"` | `<= v18` |
| Segment wire / WAL version | `wire::VERSION = 0xE9` (exact match) | every other value |
| Keeper WAL and checkpoints | `LKSEGW25`, `LKCUT006`, `LKSLOT06` | Every earlier tag |
| `KeeperHint` tag | `"logkeeper/keeper-hint/v5\0"` | `<= v4` |
| `keyhome` keyring format | `KEYRING_FORMAT = 3` | `<= 2` |
| Conformance history export | `log_history::VERSION = 20` | `<= 19` |
