# The Logkeeper ↔ RTDB contract (r4)

2026-12-03, revision 7 (fence replies signed by keepers' CA-bound
identities; revision 6: root bases, every root carries a checkable
`RootBasis`; revision 5: the history-proof anchor and fence certificates;
revision 4: epoch keys, keeper hints, paced reseal). It follows `SPEC-r4-authority.md` (SPEC r4), which
governs it. This is the interface the RTDB adapter codes against:
`journal_contract::next::log` (`contract/src/next/log/mod.rs`). Logkeeper
implements it as `logkeeper::stream::log::Log`. The contract crate
implements it as the reference `MemoryLog`.

Revision 2 (claim, release, Writer/Custody tenures, `q_W`, `extend`,
`Durability::Archived`, signed time) is deleted. Nothing reads it, and there
is no compatibility path.

## 1. Model

- A **database** `DbRef{cell, pool, db}` has one **head register**: an
  object in object storage, written only by compare-and-set
  (`If-Match`/`If-None-Match`). Its value is a `Versioned<Head>`.
  **The version rises by one per CAS (a guarantee):** `create` writes
  `HeadVersion(1)`, `adopt(…, after)` writes `after + 1`, and every
  successful `seal(db, expected, next)` writes exactly `expected + 1`; a
  refused seal writes nothing. A pool move's successor adopts with
  `after` = the old `End`'s version, so one database id never reuses a
  version across pools; a fork child (a new id) adopts with
  `HeadVersion(0)`. A caller may derive the writer's tenure epoch from it.
  - `Head::Hot{segment, writer, genesis}`: awake. One segment, one
    writer.
  - `Head::Cold{root, through, chain, basis, last_masking}`: parked. No
    keeper holds anything. `root` is opaque bytes (RTDB's
    `RootRef`/`ForkRoot`, which carry the fork basis and its cap). The image
    is exact at `through`. `chain` is the history's chain digest at
    `through` (§5). `basis` is the root's `RootBasis` (§5): what makes
    `through` and `chain` checkable.
  - `Head::End{end, root, chain, basis, successor, lost, last_masking}`:
    terminal. `chain` is the chain digest at `end`; `basis` is the fenced
    segment's (or the parked root's), and `lost` holds exactly when it is a
    declared loss's `RootBasis::Lost`.
- A **segment** has a fixed writer key, a fresh Ed25519 `segment_key`, and
  `MEMBERS = 3` keepers, one per zone. `QUORUM = 2`. Each `Member{keeper,
  zone}` names a keeper; it signs with its CA-bound identity (§3), so the
  genesis names no key. Its `SegmentGenesis`
  names `base`, `predecessor` (`Empty`, `Root{digest, through, chain, basis}`, or
  `Segment{id, base, end, members, chain, seal, fence, checkpoint}`, where `base` is the old segment's) and `masking_base`. The
  id is the first 16 bytes of `SHA-256("logkeeper/segment/v14\0" ‖
  segment_key ‖ SHA-256(genesis bytes))` (`segment_id`), so a link can
  bind the old `segment_key` to the old id from the key and the genesis
  digest alone.
- **A checkpoint at every seal.** `Next::Hot{writer, checkpoint:
  Option<DurableRoot>}`: from Hot, `checkpoint` is the sealed segment's
  newest flush root as RTDB knows it (Logkeeper cannot list RTDB's
  roots). The seal checks it before fencing (`DurableRoot::check` under
  the old genesis) and against the recovered `E` (`through ≤ E`);
  `InvalidBasis` otherwise, and from Cold. The new genesis's link carries
  it as `Checkpoint{root: DurableRoot, segment_key, genesis_digest}`;
  keepers verify it when they create the genesis, with the link's
  certificate (`Checkpoint::holds`, part of `SegmentGenesis::well_formed`:
  the key and digest recompute the old id, the seal verifies under that
  key at exactly `through` with `commit ≥ through`, `through ≤ end`;
  `Malformed` otherwise). A `ForkFrom::Flush` continuity walk and the
  successor-floor walk stop at the nearest link that carries one, as at a
  checked root.
- **Positions** (`Lsn`) run on across segments: `base = E + 1` of the
  predecessor.
- **The only authority act is `seal`.** If the head is Hot, `seal`:
  1. fences a quorum of the segment's members and recovers its end `E`;
  2. prepares `next`;
  3. compare-and-sets from `expected`.

  The writer of a new segment is the process that saw its CAS succeed
  (the writer rule).

## 2. Records

- `Record{bytes, masking}`. `masking` is one opaque bit. Logkeeper carries
  it in clear, binds it into the leaf digest, and never learns what it
  means.
- The leaf digest is
  `SHA-256("logkeeper/record/v1\0" ‖ masking u8 ‖ bytes)`
  (`next::log::leaf_digest`, `journal_history::record_digest`).
- **Client obligation: seal payloads before append.** The leaf digest is
  plain SHA-256, and chain digests sit in clear in batch seals, trim
  floors, fence certificates and roots. So the writer must seal every
  record's bytes under a fresh random nonce before `append` (RTDB's writer
  does). Otherwise anyone holding a chain digest (a keeper's disk, a
  proof, a root) can confirm a guess at a low-entropy record by hashing
  it. Logkeeper's at-rest epoch sealing (§7, SPEC r4 §2.9) is defence in
  depth, not a substitute: it hides record bytes, not digests.
- `last_masking` is the highest masking position at or below a cut. It is
  reported by:
  - `Query.last_masking`;
  - `Head::Cold/End.last_masking`;
  - `SegmentGenesis.masking_base` (carried across a park and a wake).

## 3. Operations (`trait LogApi`)

| Call | Who | Meaning |
| --- | --- | --- |
| `head(db)` | anyone in scope | A strongly consistent register read. `None` if never created. |
| `create(db, root)` | anyone in scope | Create-only `Cold{root, through: 0, chain: EMPTY_CHAIN, basis: Empty, last_masking: 0}`. `Exists` otherwise. |
| `adopt(db, root, through, chain, basis, last_masking, after)` | anyone in scope | Create-only `Cold{root, through, chain, basis, last_masking}` at version `after + 1` (the old `End`'s version for a pool move, `HeadVersion(0)` for a fork). Used for a pool move's successor (from the old `End`: its `end`, `chain` and `basis`) or a fork (`RootBasis::Fork{parent, from, cap}`, with `through = cap`). A basis that does not admit `through` and `chain` is refused (`InvalidBasis`, `InvalidFence`, `UnprovenLoss`). A `Fork` basis is also checked against the parent root fetched through the `RootFetch` hook (`set_root_fetch`): `ForkParent` if it is not the root the fork states, `RootUnavailable` if it cannot be fetched or no hook is set. |
| `seal(db, expected, next)` | see `Next` | `Next::Hot{writer, checkpoint}`: `writer` must be the caller's key; `checkpoint` (from Hot only) is the sealed segment's newest flush root, checked before fencing and against `E` (`InvalidBasis`), carried by the new genesis's link (§1). `Next::Cold{root, through, chain, leaves, last_masking}`: from Hot, `through` must equal `E` (`TailBeyondRoot`/`RootBeyondTail` otherwise), `chain` the recovered chain at `E` (`ChainMismatch{chain}` otherwise) and `leaves` empty; from Cold (a re-root `R → R′`), `leaves` are the leaf digests of the records folded on top of `R`: `through = R.through + leaves.len()` (`StaleRoot` if not forward, `InvalidBasis` on a count mismatch) and `chain = chain_fold_leaves(R.chain, leaves)` (`ChainMismatch` otherwise). `Next::End{root, successor, lost, evidence, durable}`: terminal; a loss is declared of a Hot head only, and `lost` requires `LossEvidence` covering a lost quorum. `durable: Option<DurableRoot>` comes only with `lost` (`InvalidBasis`): the declarer's newest durable flush root of the segment, `DurableRoot{root: root_digest, through, chain, seal: BatchSeal, last_masking}`. It is checked before anything is fenced: `base ≤ through`, `seal.last = through`, `seal.chain = chain`, `seal.commit ≥ through`, the seal verifies under the segment's `segment_key`, `masking_base ≤ last_masking ≤ through`, and `root` is the root's reference bytes (`root_digest(root) = durable.root`); `InvalidBasis` otherwise. The declared `End` then records `end = through`, its `chain` and `last_masking`, and `root`; without `durable`, `end = base − 1` with the base chain. Acknowledged writes above the newest durable root are lost. The root object itself is RTDB's: Logkeeper checks its reference bytes' digest, not its content. A declared loss whose fence reaches a quorum lost nothing: it is refused with `NotLost` (wire code `not-lost`, "quorum reachable") and writes nothing; the segment is fenced, and the caller runs a normal seal or failover of the same database (no `D′`, no rebind, no loss). The seal fills in `basis` and `End.chain`. |
| `append(segment, at, records)` | the segment's writer, after its own CAS | Returns `Appended{end, witnessed}` once a quorum holds the batch. Refusals: `Gap{accepted}` if `at` is not next; `Fenced`; `Expired`. |
| `query(segment)` | anyone in scope | `Query{fenced, target, commit, last_masking}`, from all three members, preferring an all-unfenced quorum. |
| `fresh(db)` | anyone in scope | The fresh-read loop (§4). |
| `read(segment, from, max)` | anyone in scope | `Page{records, committed, sealed}`. Only committed records. `Trimmed{floor}` below the trim floor. |
| `predecessor(segment)`, `genesis(id, members)` | anyone in scope | Walk older segments. `None` after a root. |
| `fence(segment)` | anyone in scope | Fence a quorum, recover `E`, re-replicate it to a quorum. Returns the quorum's `FenceCertificate`; `E` is its `end()`. A non-writer gets `NotSilent{remaining_ms}` until the writer has been silent for `q` at a keeper. |
| `trim(segment, through)` | writer | Keepers may forget records at or below a root's `through`. `last_masking` survives. Called only once the Announce naming that root is committed: the trim carries the writer's `TrimSeal` (segment key, over `"logkeeper/trim/v1\0" ‖ segment ‖ last batch end ≤ through ‖ chain there`), which attests it. The root also covers every predecessor whose recorded end is at or below `through`: once, the writer sends each predecessor in its walk without a signed floor a successor floor (`TrimSeal` message under its own segment key, co-signed by its node's CA identity under `"logkeeper/trim-successor/v1\0"`, with the walk from its genesis down to that predecessor). A writer that parks (or ends with a root) signs its own floor at `E` right after its CAS. |
| `seal_floor(db) -> LogResult<()>` | anyone in scope | For a writer that died between its parking CAS and its own floor: if the head is `Cold` (or `End` with a root or a declared loss) and its `RootBasis` checks and names a segment (`Segment{segment, end, ..}`, or `Lost` at `base − 1`), signs with the node's CA identity under `"logkeeper/trim-node/v1\0"` a floor of that segment at exactly that end (a `Lost` basis's end is its durable root's `through` when it has one), with the basis, and sends it to its members. Idempotent. The trait's default does nothing (an implementation without keeper-held epochs has nothing to attest). RTDB's `awake/<db>` timer calls it. |
| `reseal(db)`, `needs_reseal(segment)` | writer | Self-seal onto a fresh segment when a member fenced, expired or lost the old one. |
| `durable_seal(segment, through) -> LogResult<BatchSeal>` | writer | The writer's seal of the committed batch ending exactly at `through`, with its current commit index, under its own context (`"logkeeper/durable/v1\0"`, `BatchSeal::durable_message`; a batch seal never passes as one, and every `DurableRoot` check takes only this one): what a flush root at `through` keeps as `DurableRoot.seal`, so a later declared loss keeps the root with no keeper. Call it once the root is durable and before the trim through it. `NotWriter` unless this handle writes the segment, `NotFound` if `through` is no batch end it holds, `Unavailable` while uncommitted. The trait's default refuses (`NotWriter`); the reference, whose fence always reaches a quorum, never needs one. |
| `drop_segment(segment)` | anyone in scope | Hygiene. Refused (`NotFenced`, `Needed{through}`) unless `drop_admitted` holds (§5). |
| `feed(db, from, max)` | anyone in scope | A change feed's next step (default `feed_via`): `Feed::Records{records, committed}` from the segment chain, or `Feed::History{floor}`: positions at or below `floor` are no longer on keepers; read them from the write-batch history (RTDB's roots). |

## 4. Fresh reads (T2, SPEC r4 §4)

`fresh(db)` returns one of:

- `Fresh::Settled(head)`: the head is Cold or End. Answer at `through`
  (or `end`) from the root.
- `Fresh::Hot{head, segment, query}`: `query` came from an all-unfenced
  quorum after the read began and shows `commit ≥ target`. Apply records
  up to `query.target`, then answer there. `Query::answerable(applied)`
  gives the same decision for a caller that runs its own loop (`Serve`,
  `Apply`, `Requery`, `Reread`).

## 5. Lifecycle facts RTDB relies on

- **Writer's batch seals (step 0).** Each batch carries
  `BatchSeal{last, chain, commit, signature}`. The signature is under the
  genesis `segment_key`, over
  `"logkeeper/batch/v1\0" ‖ segment ‖ last ‖ chain ‖ commit`. The chain is
  `chain(p) = SHA-256(chain(p−1) ‖ leaf digest(p))` from
  `SHA-256("logkeeper/chain/v1\0" ‖ segment)`.
  - Keepers verify the signature on append and on repair. A repairer
    cannot inject a record the writer never signed (`Forged`).
  - Readers keep only a seal-covered prefix.
  - A successor's `Predecessor::Segment` binds `E` to the old writer's
    seal and chain at `E`. The new writer refuses (`Corrupted`) a
    genesis whose `E` is below a signed commit it can read from a quorum.
- **Fence certificates** (SPEC r4 §7.1 step 6). Batch seals do not
  protect `E` on their own. Each keeper signs its `Fenced` reply with its
  CA-bound identity key (the key of its mTLS certificate):
  `SignedFenced{keeper, accepted, chain, at_ms, signature}`, where `chain`
  is its chain digest at `accepted` and `at_ms` its wall clock when it
  signed. The signature is an `IdentitySignature{chain, scheme,
  signature}` over `"logkeeper/fenced/v1\0" ‖ segment u128 ‖ keeper u128 ‖
  accepted u64 ‖ chain 32 ‖ at_ms u64`; it carries the signer's
  certificate chain, so verifying needs only the cell's trust anchors. A `FenceCertificate{replies}`
  from a quorum fixes `E = max accepted` and the chain there.
  - Every next value carries it: `Predecessor::Segment.fence`, and the
    root basis (`RootBasis::Segment` or `Lost`) of `Head::Cold`,
    `Head::End`, `adopt` and `Predecessor::Root`.
  - A seal refuses to record any other `E` or chain. The successor
    writer, a waker of a Cold head, the pool-move receiver (`adopt`) and
    history-proof verifiers check it: distinct members, each reply's
    certificate chaining to the cell CA and valid at its `at_ms` (the
    keeper-witnessed signing time), its leaf naming the member with the
    keeper role, the signature verifying under the leaf's key, a quorum, `E` and chain equal to the max reply's.
    Otherwise `InvalidFence`.
  - Keepers check a genesis's predecessor before creating it (SPEC r4
    §3.2): a `Segment` link needs a quorum certificate admitting its `end`
    and `chain` above the old floor `base − 1` it names, and contiguity, a `Root` a basis admitting its `through` and `chain`.
    Otherwise the genesis is refused (`Forged`; `Log` sees `Corrupted`).
    The keeper's `StoreSettings.verifier` is the cell CA's
    (`CaIdentityVerifier`); a keeper without one takes no certificate.
  - A minority certificate (fewer than a quorum) is admissible **only** in
    a declared loss's `RootBasis::Lost`, with its `LossEvidence`, at
    `E = base − 1` and the base chain, or at its durable root's `through`
    and chain (proved by the writer's seal, not by the certificate). Every other checker requires a
    quorum, even for an empty segment. A quorum certificate never admits a
    loss.
- **Forks fail early.** `LogApi::set_root_fetch(Arc<dyn RootFetch>)` sets
  the hook that fetches a parent database's immutable root by digest
  (`FetchedRoot{bytes, db, through, chain, basis}`, decoded by the
  caller). `adopt` with a `RootBasis::Fork`, and `seal` from a `Cold` head
  whose basis is a `Fork` (the child's first wake, re-root or end), check
  the parent root through it (`check_fork_parent`): for
  `ForkFrom::Root(prev)`, the fetched root's `db` is `parent` and its
  digest, `through`, chain and basis are `prev`'s; for
  `ForkFrom::Flush{durable, ..}`, its `db` is `parent` and its digest,
  `through` and chain are `durable`'s. A mismatch is `ForkParent`; no hook,
  or no root, is `RootUnavailable` (fail closed). After that the basis is
  immutable, so static checks suffice. The hook is per `Log`, and per
  handle in the reference log. `RootFetch`, `FetchedRoot` and `NoRoots`
  live in `next::log`; journal-history re-exports them.
- **Root bases.** Every root names a `RootBasis`; there is no absent
  case, so a head stripped of its basis fails every reader:

  ```rust
  enum RootBasis {
      Empty,                                   // create only: through 0, EMPTY_CHAIN
      Segment { segment, base, members, end, certificate }, // park/end from Hot: a quorum certificate, through = end
      Lost { genesis: Box<SegmentGenesis>, certificate, evidence, durable: Option<DurableRoot> }, // declared loss: minority certificate + LossEvidence; through = durable.through, else base − 1
      Reroot { prev: RootPrev },               // Cold → Cold: ≥ 1 leaf folded on prev
      Fork { parent: DbRef, from: ForkFrom, cap: Lsn }, // a fork child: no leaves; through = cap ≤ from's through
      Flush(Box<FlushBasis>),                  // a flush root's own basis, stored in every flush root object
  }
  struct RootPrev { root: [u8; 32] /* root_digest(R) */, through, chain, basis: RootBasis, leaves: Vec<Digest32> }
  enum ForkFrom {
      Root(Box<RootPrev>),                    // a root Logkeeper already checked (parked, ended, a link's)
      Flush { durable: DurableRoot, segment: Box<SegmentGenesis>, walk: Vec<SegmentGenesis>, prior: Option<Box<RootPrev>> }, // an awake parent's flush root F
  }
  struct FlushBasis { segment: Box<SegmentGenesis>, seal: BatchSeal /* durable context */, walk: Vec<SegmentGenesis>, prior: Option<Box<RootPrev>> }
  struct DurableRoot { root: [u8; 32] /* root_digest */, through: Lsn, chain: Digest32, seal: BatchSeal, last_masking: Lsn }
  ```

  `RootBasis::check(through, chain)` holds iff: `Empty` at 0 with
  `EMPTY_CHAIN`; `Segment` with `through = end` under a quorum
  certificate; `Lost` with evidence covering a lost quorum and a minority
  certificate, at `base − 1` with the base chain, or, with `durable`, at
  `durable.through` with `durable.chain` where `DurableRoot::verifies`
  under the carried genesis (`base ≤ through`, the seal at exactly
  `through` with that chain and `commit ≥ through`, signed under the
  genesis's `segment_key`, `masking_base ≤ last_masking ≤ through`) and a
  certificate reply at exactly `through` holds the same chain (a reply at
  another `accepted` carries no chain at `through`, so it cannot be
  cross-checked); `Reroot` when `prev` checks on its own basis and
  `through`, `chain` are `prev`'s with at least one leaf folded on;
  `Fork` when `from` checks, `cap ≤` its `through`, `through = cap`, and
  `chain` is its chain when `cap` is its `through` (below it no leaves name
  the chain at `cap`, so it is not checked; inherited proofs anchor on the
  parent root instead). `ForkFrom::Root(prev)` checks when `prev` carries
  no leaves and holds on its own basis. `ForkFrom::Flush` names an awake
  parent's fresh flush root `F`, so a fork never parks its parent: `F` is
  a `DurableRoot` that checks under `segment` (`DurableRoot::check`: the
  writer's seal at exactly `through` with that chain and `commit ≥
  through`, under `segment.segment_key`, `base ≤ through`), `segment.db`
  is the fork's `parent` (a valid seal from another database's segment is
  refused), and `segment` is continuous with `prior`, the parent's last
  checked root: following `Predecessor::Segment` links from `segment`
  (each link's quorum fence certificate admitting its `end` and chain;
  `walk` holds the older segments' geneses, newest first, each the
  previous link's by id, base, members and the parent's db), the walk ends
  at the nearest link carrying a `Checkpoint` (then `prior` is `None` and
  the walk holds no genesis past that link), or at a `Predecessor::Root`
  equal to `prior` (digest, `through`, chain, basis; `prior` carries no
  leaves and holds on its own basis). At most `MAX_FORK_WALK = 16` links
  (the successor floors' bound): a longer walk, or one cut at 16 with
  another segment link to follow, is refused with `ChainTooLong{links,
  max}`, also when no checkpoint is within 16 links. Every other mismatch is `InvalidBasis` (`InvalidFence` for a link
  certificate). The
  child reads the parent root filtered to positions `≤ cap` (RTDB's
  read-time filter; its `read_floor` is RTDB's and not checked here). `Head::check_basis` adds that an `End` is
  `lost` exactly when its basis is `Lost`, and that a `Lost` basis with a
  durable root names the head's root bytes (`InvalidBasis`). `seal` (from Cold), `adopt`,
  the wake path and proof verifiers all check it. An `End` inherits its
  predecessor's basis (a Cold head's, or the one its fence built). A
  `Segment` basis names the segment by id, base and members only; a
  reader holding the genesis checks them against it. A `Lost` basis
  carries the whole genesis, so the durable seal's key is bound to the
  segment id by the basis alone (it nests at most that genesis's own
  `Predecessor::Root` basis).
  - There is no separate fence key: no `fence.key`, no `fence_key` in a
    hint or a node's configuration. A key a hint might advertise would be
    trusted only as far as the hint; the certificate chain is checked
    against the CA. A renewed certificate (a new key) leaves earlier
    replies valid, because each is judged at its own `at_ms`.
  - Verifiers implement `IdentityVerifier` (`next::log::identity`):
    Logkeeper's `transport::CaIdentityVerifier` checks the chain to the cell
    CA, the keeper role and the node id. `TestIdentities` stands in for
    tests. `Log`, history-proof verification and the reference log all
    take one.
- **Chain digests at roots.** `Head::Cold.chain` is the history's chain
  digest at `through`; `End.chain` at `end`; a wake copies it into
  `Predecessor::Root.chain`. A segment's chain starts at
  `chain_base(id)`, and the id commits to its predecessor's chain, so the
  chain runs on through the whole history. `chain_fold(start, records)`
  computes it.
- **Keeper-witnessed time.** `Appended.witnessed` is a
  `TimeWitness{lo, hi, acks: Vec<(KeeperId, i64)>}`: each acking keeper's
  wall clock, in µs since the Unix epoch, when it accepted the batch.
  `lo`/`hi` are the minimum and maximum. It is a witness only. Keepers never
  refuse, reorder or delay on it. An empty batch has no witness.
- **`End` carries `last_masking`**, `chain` and `basis`, so a pool move's
  successor adopts them (`adopt(…, end, chain, basis, last_masking)`).
- **Keeper expiry.** A segment with zero records and no append since
  genesis for the expiry period (default 6 h, at least 60 × `q`) is dropped
  by its keepers to a tombstone `{fenced, accepted: base − 1, commit_seen, last_masking}`.
  - An append or beacon to it fails with `LogError::Expired`, and
    `needs_reseal` turns true. The writer self-seals.
  - No data is at risk: `E = base − 1`.
- **`drop_segment` is guarded.** It drops nothing unless both of these
  hold:
  - the segment is fenced (`NotFenced` otherwise);
  - the database no longer needs it (`Needed{through}` otherwise): the head
    does not name it, no predecessor chain from the head reaches it before
    a root, and the newest root's `through` (Cold `through`, or `End.end`
    with a root) is at or above the segment's end.
- **`Trimmed{floor}`**: `floor` is the highest trimmed position. The first
  readable one is `floor + 1`.

## 6. Errors (`LogError`)

`Fenced`, `NotWriter`, `NotSilent{remaining_ms}`, `NotInScope`,
`Gap{accepted}`, `Full`, `NotFound`, `Exists`, `FormatUnsupported`,
`Moved{current}`, `Ended`, `TailBeyondRoot{end}`, `RootBeyondTail{end}`,
`ChainTooLong{links, max}` (wire code `chain-too-long`: a
`ForkFrom::Flush` continuity walk needs more than `max = 16` segment
links to reach its prior root; fork from a nearer root instead),
`UnprovenLoss`, `StaleRoot{through}`, `ChainMismatch{chain}` (a park's
chain is not the recovered one, `chain`), `InvalidFence` (a fence
certificate does not admit the recorded end), `Trimmed{floor}`, `NotFenced`,
`Needed{through}`, `Expired`, `TooLarge{max}`, `Punctured` (every member
that answered holds those records only under a forgotten epoch key: read
them from the roots), `Busy` (throttled; retry),
`Unavailable` (no quorum, or an unknown outcome: a mutation may have taken
effect), `Corrupted`.

## 7. Logkeeper-only surface

- `NodeConfig` is the node's configuration. Its fields: cell, pool,
  `registers` (`s3://bucket`), `quiet_ms`, `beacon_interval_ms`,
  `delay_bound_ms` (beacons ≤ (q − d_max)/2), `keepers` (configured: id,
  zone, address), `keeper_hints`, certificate, key and CA.
  `NodeConfig::connect()` gives a `Log` and, with `keeper_hints`, a
  `KeeperDirectory` whose `refresh(&log)` the node runs periodically.
- **Keeper selection** (SPEC r4 §5.4). Keepers advertise
  `hints::KeeperHint` at `keeper/<cell>/<zone>/<ring>/<keeper>`; there is no
  roster. `hints::keeper_set(hints, now)` keeps the live, `Serving`,
  non-full hints that read `LOG_FORMAT`; `Log::set_keepers` installs it. A
  new segment takes the top rendezvous candidate `H(nonce, keeper)` in each
  of the three top-scoring zones. A member whose genesis fails (a stale
  hint) is replaced by its zone's next candidate under the same nonce.
- **At-rest epoch keys** (SPEC r4 §2.9). The key home implements
  `journal_contract::epoch::EpochKeys`, re-exported unchanged at
  `logkeeper::stream::log::epoch::EpochKeys` (with `EpochScope`, `EpochKey`,
  `Key32` and `EpochKeyError`). The `keyhome` crate in this workspace
  implements it with its `logkeeper` feature (`KeyHomeEpochKeys`), which
  depends on `journal-contract` only:

  ```rust
  pub struct EpochScope { pub cell: String, pub pool: String }
  pub struct EpochKey { pub key: Key32, pub valid_for: Duration }
  pub trait EpochKeys: Send + Sync {
      fn epoch_key<'a>(&'a self, scope: &'a EpochScope, day: u32)
          -> BoxFuture<'a, Result<EpochKey, EpochKeyError>>; // create-only
      fn forget_epoch<'a>(&'a self, scope: &'a EpochScope, day: u32)
          -> BoxFuture<'a, Result<(), EpochKeyError>>;      // idempotent
  }
  ```

  `EpochKeyError` is `Punctured | Unavailable | Busy | Corrupt | Invalid`
  (the last four carry a message). `Key32` zeroizes on drop.
  `valid_for` is the time left on the key home's own lease of the key, at
  most `L_key` (`L_key` for a key read from the source of truth); the
  keeper uses the key at most `min(L_key, valid_for)` after the call, so a
  forgotten key is usable for at most one `L_key` in all. `day` is
  days since the Unix epoch by the keeper's clock. `forget_epoch` deletes
  the key for every keeper of the scope. Logkeeper calls it only when
  `hints::forget_admitted` holds (coverage, not liveness):
  1. every keeper with a hint (live or expired) whose `born` is at or
     before the day has published its day manifest in its own slot
     (`keeper/<cell>/manifest/<day>/<keeper>`: each segment's highest
     position held of the day), signed with its CA-bound identity key
     under the context `"logkeeper/manifest/v1\0"`, or is retired
     through the day;
  2. every entry `(segment, p)` of those manifests is covered: some
     keeper published (`keeper/<cell>/floors/<keeper>`) a floor seal of
     the segment through `p` or later that verifies against the genesis
     published with it: the writer's `TrimSeal` under its segment key; a
     successor's (signed under the successor's segment key and
     co-signed by the node its genesis names as `writer_node`, whose
     predecessor walk reaches the segment at exactly that end with a
     valid quorum fence certificate on every link); or an in-scope
     node's, at exactly the end a parked head's `RootBasis` recorded,
     with that basis; or the parking writer's own, signed under its
     segment key right after its CAS, with that basis. Every floor but the
     writer's ordinary trim proves the segment **sealed** at its `through`,
     and by T1(c) nothing of a sealed segment above its end was committed:
     such a floor covers the segment's entries above `through` too (a
     minority member's uncommitted copies). An ordinary trim never does,
     even at the segment's current end, since the writer may still
     append;
  3. the forgetting keeper holds none of the day and the day is at least
     two days old.

  No keeper can forge another's way out: an unsigned or mis-signed
  manifest leaves its keeper unaccounted, a floor signed by neither the
  writer, a successor's writer node nor an in-scope node covers nothing, and retirements are read only from
  `retire/<cell>/`, which the keeper role cannot write.

  A keeper that restarted empty vouches only for days after its restart
  (`since` in its hint) and seals under none before it. A keeper never
  seals under a day older than the newest forgotten one: it learns that
  day from the hints, or from a `Punctured` answer for its own day, and
  moves past it without re-creating the key. A keeper whose disk is gone
  is retired by an operator with evidence: `logkeeper retire --bucket
  s3://B --cell C --keeper UUID --through DAY|all --evidence TEXT`
  (`hints::retire`), which publishes `retire/<cell>/<keeper>`. With
  `Config.hints` the keeper stores no record before its first hint is
  published; every keeper of a cell advertises, or none does. No `head/`
  access. IAM: the keeper role writes `keeper/<cell>/*` (hints, manifests,
  floors) and reads `keeper/<cell>/*` and `retire/<cell>/*`; only the
  operator role writes `retire/<cell>/*`.
  The keeper is served with `transport::Config::serve_with_keys(…, keys)`.
- **Q20.** `Log::oldest_epoch_held(segment)` is the oldest epoch of a
  record this writer appended and has not trimmed. A writer whose answer is
  before today flushes and trims, so an idle awake database never pins an
  epoch key. `SegmentStore::oldest_epoch_held(scope)` is the keeper's view.
- **Zone loss** (SPEC r4 §5.6, Q7, Q8). `Log::reseal_paced(queue, dbs,
  unflushed)` reseals heaviest `unflushed` first (the caller's weight,
  e.g. unflushed bytes) through `recovery::ResealQueue` (an `Admission`
  with a rate and an in-flight bound). `Busy` requeues and never fails.
- `conformance::log::run` is the suite every `LogApi` must pass.
  `conformance::log_history` records a history (`Recorder`), exports it as
  JSONL (header `{"version":13}`, one `Call` per line), and checks it
  (`check`: one winner per head version, T1(a), T1(b), T2(i), T2(iii)).
  `contract/replay` (`contract-check`) checks an export from stdin.

## 8. History proofs (r4)

`journal_history::proof::InclusionProof` shows that a record is in a
database's history. It is checked against the current head, read by a
strongly consistent GET: `proof.verify(&db, &head) -> Result<Verified,
ProofError>`.

**The anchor** is the head value:

- `Hot`: its genesis, and through it the walk; for `Anchor::Root`, the
  root the walk ends at, or the newest checkpoint: the flush root the
  head's (or the walk's last) link carries, its key bound to the link's
  id and its chain proved by that writer's durable seal;
- `Cold`: the root's `chain` at `through`, once its basis checks
  (`Head::check_basis`);
- `End` with a root: `chain` at `end`, once its basis checks. An `End`
  without a root anchors nothing (`NoAnchor`). A declared loss with a
  durable root anchors at the durable root's `through` and chain, proved
  by the lost segment's writer seal: records at or below it verify, those
  above it (lost) do not (`Chain`).

A `Predecessor::Root` on the walk anchors only when its basis checks, and
a `Segment`/`Lost` basis there must name the segment it sealed. A root
whose basis fails is refused (`Basis`; `Fence` for a certificate that
does not admit it): an orphan root under another root's genuine
certificate, a stripped basis, an `End` whose `lost` disagrees with its
basis.

**The walk.** Each genesis carries its predecessor: `Segment{id, base, end,
chain, seal, fence}` or `Root{digest, through, chain, basis}`. A segment id is the
digest of its genesis, so the head's genesis authenticates every older
genesis the proof supplies. Each `Segment` link must satisfy its fence
certificate against the older genesis (`ProofError::Fence`).

**A proof of record `p` in segment `S` is valid iff:**

- (a) `S`'s writer sealed it: the steps from `p` reach a `BatchSeal` of
  `S` with that seal's `last` and `chain`, and the seal verifies under
  `S`'s genesis `segment_key` (the key `genesis.writer` made for `S`);
  and
- (b) either
  - `Anchor::Segment`: the walk from the head reaches `S`, and `p` is
    committed. When `S` is not the head's own segment, `p ≤ E(S)`. When it
    is, `p ≤ seal.commit`: the batch seal signs `(segment, last, chain,
    commit)` with `commit` the writer's commit index at signing time, so a
    later batch's seal or a beacon's covers earlier positions. Once `S` is
    fenced, the proof may instead carry a quorum fence certificate of `S`
    with `p ≤ E(S)`, its max `accepted`. Otherwise `Uncommitted`, even
    while `S` is the head's segment; or
  - `Anchor::Root`: the walk reaches a root (the head's own `Cold`/`End`
    root, or a `Predecessor::Root` on the walk), `p ≤ through`, and the
    chain from `p` reaches the root's `chain` at `through`. Only a root the
    head reaches counts: a root no head names (a losing parker's, or one
    abandoned before its CAS) vouches for nothing.

**Format** (`logkeeper/proof/v3`, big-endian):

| Field | Bytes |
| --- | --- |
| tag | `"logkeeper/proof/v3\0"` |
| `position` | u64 |
| `record` | masking u8, then u32 length and bytes |
| `segment` | `S`'s genesis, u32 length and canonical bytes |
| `before` | 32: `S`'s chain digest at `p − 1` |
| `seal` | 112: `S`'s writer's `BatchSeal` with `last ≥ p` |
| `steps` | u32 count; each u8 0 and a 32-byte leaf digest, or u8 1 and a genesis (u32 length and bytes): the next segment, whose predecessor ends at the current position with the current chain |
| `walk` | u32 count; each a genesis (u32 length and bytes): the geneses below the head's, newest first |
| `anchor` | u8: 0 `Segment`, 1 `Root` |
| `fence` | u8 0, or 1 and a fence certificate of `S` (u8 count; keeper u128, accepted u64, chain 32, signature 64 each) |

Leaf digests are the masking-bound record digests (§2), so a flipped
masking bit breaks the chain. A root-anchored proof of a record in an
older segment crosses segments by `Step::Genesis` hops.

**Proof size.** A root-anchored proof is linear in the distance from `p`
to the root's `through`: one 32-byte leaf per position, plus a genesis per
segment crossed, plus whatever the root's basis carries (a re-root's
folded leaves, each fence reply's certificate chain). A proof of an old
record under a much newer root can be large. The fix is a Merkle mountain
range over the leaves, committed in roots, so a proof is logarithmic in
that distance; it changes the root and proof formats (an L8 format bump)
and is not done.

**Errors** (`ProofError`): `Encoding`, `Genesis` (another database, or
malformed), `Seal` (a forged seal, or another writer's), `Chain` (the steps
reach neither the seal's nor the root's chain), `Unreachable` (the head's
walk does not reach `S`), `BeyondEnd` (`p > E(S)`), `Uncommitted` (the
head's own segment, `p` above `seal.commit` and no quorum certificate
reaching it), `Basis`, `Fence`, `NoAnchor`, `ForkParent` (a fork's parent
root is not the one it states, or more than `D_FORK` forks),
`RootUnavailable` (an inherited record and no fetchable parent root),
`HistoryWindow` (the record is below the caller's read floor).

**Anchors, not descent.** A record is proved by chain extension from `p`
to the newest verified root of the database its chain ends in: the
head's root, the root the walk ends at, or the newest checkpoint, one or
two hops from the head. The chain runs on across segments (every genesis
commits to its predecessor's chain at `E`), so a database's own records
never hop down its roots or checkpoints, however many seals lie between:
the proof carries the leaves and geneses from `p` to the anchor, and its
size is linear in that distance. The 16-link bound applies only to an
anchor's own basis (a `ForkFrom::Flush` or `FlushBasis` walk), which is
always short, never to the record's age.

**Inherited records (forks).** A fork child's root basis is
`Fork{parent, from, cap}`: `from` is `Root(RootPrev{root, through, chain,
basis, leaves: []})` (a parent root's reference digest, its chain at
`through`, its own basis) or `Flush{durable, segment, walk, prior}` (an
awake parent's flush root `F`), and the cut `cap ≤ through`. A fork
carries no leaves. A record at or below the cap is inherited (above it,
`BeyondEnd`): its anchor is the parent root the first fork covering it
names (through re-roots), not the child's chain at `cap`. That root is
verified once: a `Root` is fetched through the caller's `RootFetch` and
must be the parent's, with the named digest, `through`, chain and basis
(`ForkParent`; `RootUnavailable` without it); `F` is proved by the parent
writer's durable seal, and a fetched `F` is a cross-check (its
`FetchedRoot.db`, digest, `through` and chain). The record's chain then
extends to that anchor; it enters a newer database only at a fork
boundary in the steps: a `Step::Genesis` of another database whose
`Predecessor::Root` has a `Fork` basis naming the database it leaves, cut
exactly at the current position (`Genesis` otherwise). At most `D_FORK =
8` forks nest in the anchor's basis or are crossed. A grandparent's record
inherited through a checkpointed `Flush` fork thus extends from its own
segment, across the parent's fork boundary, through the parent's
segments and checkpoint links, to `F`: no root below `F` is fetched.
**Every flush root stores its own basis**, `RootBasis::Flush(FlushBasis{
segment, seal, walk, prior})`: the flushing Hot segment's genesis, the
writer's durable seal at the root's `through`, and the continuity to the
nearest checked root (a `Predecessor::Root` equal to `prior`, or the
nearest checkpoint); it checks like `ForkFrom::Flush` without a root
digest, so the object can hold it. RTDB writes it into every flush root,
and `FetchedRoot.basis` returns it. The parent's current head is never
read. `verify` is `verify_with` with `NoRoots` and floor 0.

**The history window.** `proof.verify_with(&db, &head, verifier, roots,
floor)` refuses a record below `floor` (`HistoryWindow`). Logkeeper cannot
read the read floor (roots are opaque), so the caller MUST pass the
database's folded `read_floor`: a proof below it is not in-window, even
when it is sound.

**Re-root leaves are a stated trust.** A re-root's `leaves` are the
writer's statement of what it folded on top of `R`. The verifier checks
that they fold `R`'s chain to the new root's chain, so a re-root can only
add records, but it cannot check that the leaves are the records the root
object holds: that is trusted at the writer's level, like the root bytes.

## 9. Known gaps

- **U18 key retirement is covered by epoch keys** (phase 4, SPEC r4
  §2.9). Keepers seal every stored record under the daily epoch key of its
  `{cell, pool}`; once a day is trimmed everywhere its key is forgotten
  and every copy of those records is unreadable. Per-segment
  `segment_key`s are ephemeral; the writer holds the private half only in
  memory. Nothing else needs retiring.
- **The cell-wide forget can wait on an operator.** A keeper that died
  before publishing a day's manifest, or restarted empty before its
  manifest of a day went out, blocks the forget of that day until it is
  retired (`logkeeper retire`). A record held untrimmed past its epoch
  (a writer that broke Q20) blocks it until trimmed. Both are liveness
  only: the key stays, and so do the records.
- **A retirement is the operator's word.** It is void while the keeper's
  hint is live and vouches for a retired day; otherwise a retirement of a
  keeper that is only partitioned, not lost, can forget a key its copies
  still need.
- **History proofs over a cold re-root** are closed: a re-root carries
  the leaves it folded (`RootBasis::Reroot`), so its chain is checked as
  the previous root's chain with them folded on. A buggy restore can add
  records on top of `R`, never rewrite it. The leaves themselves are the
  caller's statement of what it folded.
- **A fork's parent root** is closed for proofs: the verifier fetches the
  immutable parent root through the caller's `RootFetch` and checks it
  against the fork, recursively up to `D_FORK` (§8). `adopt` and `seal`
  fail early (§3): they fetch the parent root once, then the immutable
  basis is checked statically.
- **Identity renewal needs a restart.** A keeper signs fence replies with
  the TLS identity it loaded at start. It picks up a renewed certificate
  only on restart; once its certificate expires, its fence replies no
  longer verify, so a failover that needs that keeper's reply cannot
  reach a quorum (liveness, not safety). Operators alert at about 2/3 of
  the certificate's lifetime and restart the keeper. A hot reload is a
  later item (IMPLEMENTATION §6).
- **Proofs of the hot segment's tail** are closed: a proof of the head's
  own segment needs `p ≤ seal.commit` or a quorum fence certificate
  reaching `p` (§8), so a record that reached only a minority never
  verifies.

## §0 interface (staging)

The `IDEAL.md` §0 target interface is on main as an additive module,
`journal_contract::next::log::ideal` (`contract/src/next/log/ideal.rs`).
Nothing uses it yet. The §0 cutover moves its types into
`next::log` and deletes the types they replace. Until then, consumers
code against the module. It holds:

- `SegmentHeader`: a genesis with `predecessor` replaced by
  `predecessor_digest`. A segment's id is the first 16 bytes of
  `SHA-256("logkeeper/segment/v17\0" ‖ header bytes)`, so a genesis's id
  is its header's id.
- `Checkpoint { db, through, chain, root, last_masking, evidence }`, where
  the evidence is `Committed { genesis, batch_seal }` or
  `Sealed { genesis, fence_certificate }`. One check verifies it:
  `Checkpoint::verify(verifier, fetch)`.
- `RootBasis::{Empty, Checkpoint, Fork, Reroot, Lost}` and the §0
  `Predecessor`, `SegmentGenesis`, `Head`, `Next` and `Fresh`.
- `SignKind`, the closed set of signature kinds. Each kind has one
  context, `"logkeeper/<kind>/v1\0"`. Batch and Checkpoint signatures use
  the segment writer key. Fenced and Attestation signatures use the CA
  identity key.
- `SegmentKeys`, for `K_S` at `keys/<domain>/seg/<segment>`, wrapped under
  the pool KEK at `keys/<domain>/kek/<pool>`. Also the
  `seal_record_payload` and `open_record_payload` helpers and
  `ciphertext_leaf`.
- `IdealLogApi`, which adds `drop_segment` (refused unless
  `coverage.through ≥ E(S)`, see `drop_admitted`) and the `D_seg` roll.
