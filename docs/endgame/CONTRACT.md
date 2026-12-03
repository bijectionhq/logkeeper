# The Logkeeper ↔ RTDB contract (r4)

2026-12-03, revision 4 (phase 4: epoch keys, keeper hints, paced reseal). It follows `SPEC-r4-authority.md` (SPEC r4), which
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
  - `Head::Hot{segment, writer, genesis}`: awake. One segment, one
    writer.
  - `Head::Cold{root, through, last_masking}`: parked. No keeper holds
    anything. `root` is opaque bytes (RTDB's `RootRef`/`ForkRoot`, which
    carry the fork basis and its cap). The image is exact at `through`.
  - `Head::End{end, root, successor, lost, last_masking}`: terminal.
- A **segment** has a fixed writer key, a fresh Ed25519 `segment_key`, and
  `MEMBERS = 3` keepers, one per zone. `QUORUM = 2`. Its `SegmentGenesis`
  names `base`, `predecessor` (`Empty`, `Root{digest, through}`, or
  `Segment{id, end, members, chain, seal}`) and `masking_base`. The id is
  the digest of the genesis.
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
  `SHA-256("logkeeper/record/v1\0" ‖ masking u8 ‖ bytes)`. It equals
  `journal_history::attest::record_digest`.
- `last_masking` is the highest masking position at or below a cut. It is
  reported by:
  - `Query.last_masking`;
  - `Head::Cold/End.last_masking`;
  - `SegmentGenesis.masking_base` (carried across a park and a wake).

## 3. Operations (`trait LogApi`)

| Call | Who | Meaning |
| --- | --- | --- |
| `head(db)` | anyone in scope | A strongly consistent register read. `None` if never created. |
| `create(db, root)` | anyone in scope | Create-only `Cold{root, through: 0, last_masking: 0}`. `Exists` otherwise. |
| `adopt(db, root, through, last_masking)` | anyone in scope | Create-only `Cold{root, through, last_masking}`. Used for a pool move's successor (from the old `End`) or a fork. |
| `seal(db, expected, next)` | see `Next` | `Next::Hot{writer}`: `writer` must be the caller's key. `Next::Cold{root, through, last_masking}`: from Hot, `through` must equal `E` (`TailBeyondRoot`/`RootBeyondTail` otherwise); from Cold, it must move strictly forward (`StaleRoot`). `Next::End{root, successor, lost, evidence}`: terminal; `lost` requires `LossEvidence` covering a lost quorum. |
| `append(segment, at, records)` | the segment's writer, after its own CAS | Returns `Appended{end, witnessed}` once a quorum holds the batch. Refusals: `Gap{accepted}` if `at` is not next; `Fenced`; `Expired`. |
| `query(segment)` | anyone in scope | `Query{fenced, target, commit, last_masking}`, from all three members, preferring an all-unfenced quorum. |
| `fresh(db)` | anyone in scope | The fresh-read loop (§4). |
| `read(segment, from, max)` | anyone in scope | `Page{records, committed, sealed}`. Only committed records. `Trimmed{floor}` below the trim floor. |
| `predecessor(segment)`, `genesis(id, members)` | anyone in scope | Walk older segments. `None` after a root. |
| `fence(segment)` | anyone in scope | Fence a quorum, recover `E`, re-replicate it to a quorum. A non-writer gets `NotSilent{remaining_ms}` until the writer has been silent for `q` at a keeper. |
| `trim(segment, through)` | writer | Keepers may forget records at or below a root's `through`. `last_masking` survives. |
| `reseal(db)`, `needs_reseal(segment)` | writer | Self-seal onto a fresh segment when a member fenced, expired or lost the old one. |
| `drop_segment(segment)` | anyone in scope | Hygiene. Refused (`NotFenced`, `Needed{through}`) unless `drop_admitted` holds (§5). |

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
- **Keeper-witnessed time.** `Appended.witnessed` is a
  `TimeWitness{lo, hi, acks: Vec<(KeeperId, i64)>}`: each acking keeper's
  wall clock, in µs since the Unix epoch, when it accepted the batch.
  `lo`/`hi` are the minimum and maximum. It is a witness only. Keepers never
  refuse, reorder or delay on it. An empty batch has no witness.
- **`End` carries `last_masking`**, so a pool move's successor adopts it
  (`adopt(…, end, last_masking)`).
- **Keeper expiry.** A segment with zero records and no append since
  genesis for the expiry period (default 6 h, at least 60 × `q`) is dropped
  by its keepers to a tombstone `{fenced, accepted: base − 1}`.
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
`UnprovenLoss`, `StaleRoot{through}`, `Trimmed{floor}`, `NotFenced`,
`Needed{through}`, `Expired`, `TooLarge{max}`, `Punctured` (every member
that answered holds those records only under a forgotten epoch key: read
them from the roots), `Busy` (throttled; retry),
`Unavailable` (no quorum, or an unknown outcome: a mutation may have taken
effect), `Corrupted`.

## 7. Logkeeper-only surface

- `Log::feed(db, from, max) -> Feed`:
  - `Records{records, committed}` from the segment chain;
  - `History{floor}`: positions at or below `floor` are no longer on
    keepers. Read them from the write-batch history (RTDB's roots).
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
- **At-rest epoch keys** (SPEC r4 §2.9). RTDB's key home implements
  `logkeeper::stream::log::epoch::EpochKeys`:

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
  the key for every keeper of the scope; Logkeeper calls it only once every
  live keeper hint of the cell reports the day gone (§8).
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
  JSONL (header `{"version":4}`, one `Call` per line), and checks it
  (`check`: one winner per head version, T1(a), T1(b), T2(i), T2(iii)).
  `contract/replay` (`contract-check`) checks an export from stdin.

## 8. Known gaps

- **U18 key retirement is covered by epoch keys** (phase 4, SPEC r4
  §2.9). Keepers seal every stored record under the daily epoch key of its
  `{cell, pool}`; once a day is trimmed everywhere its key is forgotten
  and every copy of those records is unreadable. Per-segment
  `segment_key`s are ephemeral; the writer holds the private half only in
  memory. Nothing else needs retiring.
- **Cell-wide forgetting trusts live hints.** A day's key is forgotten
  once every *live* keeper hint reports it gone. A keeper whose hint
  expired (dead or partitioned) does not block; records it still holds of
  that day are root-covered if their writer kept Q20, and are otherwise
  lost with that keeper, as with any member loss.
- The history proofs (`journal-history::attest`) verify archived rev-3
  histories under a roster anchor. r4 has no roster, so they have no r4
  trust anchor yet (IMPLEMENTATION §5).
