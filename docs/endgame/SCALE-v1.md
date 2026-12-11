# SCALE-v1: constant per-operation cost in the size of the cell

> Historical design record. The current specification covers [bounded work](SPEC.md#12-bounded-work) and the [owner feed](SPEC.md#11-pool-change-feed).
> The [contract](CONTRACT.md) defines the active API and encodings.


Status: approved by the owner 2026-12-04; S1–S5 and v1.1's S6–S8 built (unverified): written and landed, nothing compiled, run or
proved until the final pass (`VERIFY-DEBT.md`; `docs/endgame/TRACE.md` § SCALE-v1).

## Rule (normative)

Every Logkeeper operation's cost (requests, objects read, keepers contacted, CPU) is **constant in the number of
databases, keepers and nodes in the cell**. Per-database work may grow only with that database's own size. Anything
shared across the cell is sharded, and each caller reads a fixed number of shards.

Once a segment exists its genesis names its three members; appends, reads, feeds, fences, repairs and drops address
those members directly. The cell-wide keeper view is needed only for (a) placing a new segment and (b) the witness.
SCALE-v1 bounds both, and removes the one cell-wide listing in key handling.

## S1. Sharded keeper hints

- Layout: a keeper publishes its hint at `hint/<cell>/<zone>/<bucket>/<keeper>`, `bucket = h(keeper) mod B`, with
  `B = HINT_BUCKETS` (default 64, a cell constant fixed at cell creation; changing it is a cell migration).
- Each bucket also has a summary object `hint/<cell>/<zone>/<bucket>/_members`: the bucket's live members with
  their hint and load, rewritten by keepers with compare-and-set on join, renew and leave (best effort; members past
  TTL are dropped by the next writer). A reader does one GET per bucket; if the summary is missing it falls back to a
  prefix LIST of that bucket only.
- A node reads `b = NODE_BUCKETS` (default 3) buckets per zone, chosen by rendezvous rank of `h(node, zone, bucket)`.
  If a chosen bucket has no live member it reads its next-ranked bucket, up to `b + 2` per zone.
- Cost per node refresh: at most `(b + 2) × zones` GETs. Independent of keepers and databases.

## S2. Bounded placement

- `KeeperHint` carries `load` (open segments) and `capacity`. `choose` ranks only the node's bucket members.
- Per zone it takes the top two rendezvous candidates for `(nonce, keeper)` and picks the one with the lower
  `load / capacity` ("power of two choices"); ties by rank. One member per zone, `members = 3` zones as today.
- Exclusion and retry on genesis failure are unchanged; an exhausted zone falls back to the node's next bucket.
- Cost per genesis: `2 × zones` candidates scored. Independent of keepers.

## S3. Bounded witness

- A witness asks `W = QUORUM + 1` zones, one keeper per zone (two if the zone's first answer fails), picked from the
  node's buckets by rendezvous on `(node, nonce)`. Success rule unchanged: verified answers from `QUORUM` distinct
  zones, inliers by the median rule.
- Reuse is opt-in per call, never the default. `Clock::witness(scope, nonce)` is always a fresh round (bounded as
  above): its answers are signed over the caller's nonce, which is how a caller proves freshness, and a reused
  interval cannot carry a new caller's nonce. The separate, additive `Clock::bounded_time(scope) -> Witnessed`
  carries no caller nonce and may reuse: a `Witnessed{lo, hi}` obtained at local monotonic `t0` (by a witness
  round, or from a writer's append acks) is valid at `t` as `{lo + (t − t0) − drift(t − t0), hi + (t − t0) +
  drift(t − t0)}`, widening both ends (the lower bound down and the upper bound up, never a bare shift: erasure
  deadlines read the lower bound, deadline-margin incidents the upper), while `t − t0 ≤ WITNESS_REUSE` (default
  1 s, `LogConfig::witness_reuse`) and neither the move of `hi` nor the widened width exceeds `MAX_WITNESS_STEP`;
  after that it asks again. `drift(e) = ceil(e × WITNESS_DRIFT_PPM / 10^6)` (1,000 ppm); `t0` is the round's end
  and `hi` is first raised by the round's duration. Its `answers` are the anchoring round's (none from acks), so
  it is not `check`-able against a caller's nonce. Writers' append acks (their median inliers, at least `QUORUM`)
  seed it, so a writing node needs no witness round; an idle node calls `witness` at most once per
  `WITNESS_REUSE` through `bounded_time`. With `QUORUM + 1` samples the median-inlier filter still applies; fewer
  than `QUORUM` distinct inlier zones is `Unreachable` (unwitnessed), never a trust in fewer samples.
- Cost per witness: at most `2 × (QUORUM + 1)` requests; rate per node through `bounded_time` bounded by
  `1 / WITNESS_REUSE`.

- Refusal precedence: if fewer than `QUORUM` distinct inlier zones remain and any sampled keeper answered
  `NotInScope` (a caller in the wrong cell), the witness returns `NotInScope`; otherwise `Unreachable`.

## S4. Per-database key paths

- `K_S` lives at `keys/<domain>/db/<db>/seg/<segment>` (was `keys/<domain>/seg/<segment>`). `SegmentKeys` methods take
  the `DbRef` (breaking; RTDB adapter delta below).
- Orphan collection (item g) and drop list only `keys/<domain>/db/<db>/seg/` — cost grows with that database's
  segments only. Orphan K_S GC is implemented here: after a winning Hot CAS, delete orphans of that db below the
  installed segment and outside its chain (existing `drop_orphans` rule), now discoverable after a restart by listing
  the db's prefix rather than in-process memory only.
- KS-ORPHAN-v1 (design partner's condition, `IDEAL.md` §0): a listing alone never licenses deleting a `K_S`. The
  key's envelope records `expected`, the head version the creating genesis attempt's CAS expected (written at
  `create`). After a winning CAS to head version `h`, a listed key is deleted only if `expected < h` and no head,
  root or checkpoint names its segment (the walked predecessor chain and the checkpoints it carries); where the walk
  stopped before the database's first segment, also `expected` at or above the lowest `expected` of the walked
  segments. A key with no recorded `expected` (a crash leftover written before the field) is kept: undecidable. A
  failed or ambiguous CAS deletes nothing. Rule: `law::listed_orphan_deletable`; built (unverified) `ad3a1a61`,
  `47848f50`.
- No migration: nothing is deployed.

## S5. Scaling table (normative; enforced by test)

| Operation | Requests / objects | Depends on |
|---|---|---|
| append | 1 strongly consistent head GET and up to 3 members | constant |
| seal (Hot) | genesis to 3 + fence 3 + head CAS + K_S create | constant |
| set_annex | one head GET and one CAS on the same object, with a bounded re-read after a conflict or ambiguous reply | constant |
| public fence | 1 strongly consistent head GET and up to 3 members | constant |
| repair | 3 members | constant |
| read / feed page | members of the segments read, head GET | that db's size |
| checkpoint | local + head | constant |
| witness | ≤ 2 × (QUORUM + 1); `bounded_time` ≤ 1 round per WITNESS_REUSE | constant |
| placement (choose) | 2 × zones scored | constant |
| hint refresh (per node) | ≤ (NODE_BUCKETS + 2) × zones GETs | constant |
| drop / orphan GC | that db's K_S prefix + 3 members per segment | that db's size |
| member address lookup (a member of a segment another node placed) | ≤ depth GETs once per zone (`law::MEMBER_LOOKUP_READS`), one GET at steady state, then cached until the hint's TTL | constant |

`tests/scale.rs` (testkit `MemoryKeepers` with counting ports and counting `HintStore`/`SegmentKeys`) runs the same
workload on a cell of 10 and of 1,000 keepers (and 10 vs 10,000 databases for the K_S path) and asserts that every row's
per-operation count is equal (or within the stated bound) across sizes.

## RTDB delta

- `SegmentKeys::{create, get, delete}` take `&DbRef` (was pool + segment); `create` also takes `expected:
  HeadVersion`; new `list(&DbRef) -> Vec<ListedSegmentKey { segment, expected: Option<HeadVersion> }>`. RTDB's
  keyhome adapter and any direct callers change; `segment_key_path(domain, &DbRef, segment)` and the new
  `segment_key_prefix(domain, &DbRef)` give the path. keyhome's inherent methods take the db id
  (`create_segment_key(pool, db, segment, expected, key)`, `segment_key`/`leased_segment_key(pool, db, segment)`,
  `delete_segment_key(db, segment)`, new `list_segment_keys(pool, db)`); `KeyBucket` gains `list(prefix)` (default
  `Unsupported`: a custom bucket must implement it for orphan collection to run).
- `KeeperHint` gains `load`, `capacity` (serde default 0 / 1); the hint path changes. RTDB's hint configuration
  (`HintDiscovery`, keeper advertisement) follows the new layout; `HINT_BUCKETS` is a cell constant.
- `LogConfig` gains `node_buckets`, `witness_reuse`.
- `Clock` gains `bounded_time(scope)` (additive, with a default: a fresh `witness` under an all-zero nonce);
  `witness` keeps its meaning (always fresh, now `QUORUM + 1` zones).

## Proof tasks (Codex)

- Witness: sampling `QUORUM + 1` zones preserves the success rule and the median-inlier bound (law::witness_*).
- Reuse: the widened bound is monotone and never exceeds `MAX_WITNESS_STEP`.
- Placement: `choose` still returns one member per distinct zone; exclusion is respected.
- Orphan GC: deletes only orphans below the installed head and outside its chain (existing `orphan_deletable`), now
  with per-db listing.

## SCALE-v1.1: bounded bucket size, draining keepers, no listings (owner-approved 2026-12-04)

Built (unverified): `637be42a`, `d84c4c4f` (S6), `ca3660e5` (S7), `6178a071` (member address lookup), `27e742cb`
(S8), `e18c0c15` (tests). A node caches one depth per hash point per zone (the leaves of one zone can sit at
different depths, so a single per-zone depth would cost extra GETs whenever two targets differ); its zones come
from `NodeConfig.zones` (S8 removes the zone listing). Proof tasks: PROOF-TASKS `SCALE-S6-split-membership`,
`SCALE-S6-descent`, `SCALE-S7-choose-active`, `SCALE-S7-draining-definite`.

v1 fixes the *number* of hint objects a node reads, but with a fixed `HINT_BUCKETS` each bucket summary grows with
keepers / B, a drained-but-alive keeper can still be chosen, and an empty bucket costs a LIST. v1.1 removes all three.

### S6. Splitting buckets (extendible hashing)
- A zone's buckets form a binary trie over `h(keeper)` bits. A bucket is named by its bit prefix `p` (`""` is the
  root): summary at `hint/<cell>/<zone>/b<p>/_members`, keeper hint at `hint/<cell>/<zone>/b<p>/<keeper:032x>`.
- A summary is either `Leaf{members}` or `Split{depth}` (its children are `b<p>0` and `b<p>1`).
- Splitting: a keeper that would write a leaf with more than `MAX_BUCKET_MEMBERS` (64) members instead writes both
  children (each with the members whose next hash bit matches, possibly empty) and then CASes the parent to `Split`.
  Keepers whose own bucket split move their hint into the child on their next renew. Buckets never merge; a leaf only
  shrinks by TTL.
- Reading: a node targets `NODE_BUCKETS` hash points per zone, `t = h(node, zone, i)`. For each it reads the bucket at
  its cached depth for that zone (start at the root); `Split` → descend along `t`'s next bit; missing → ascend one
  level (a split may not be visible yet). Cached depth makes the steady-state cost one GET per target.
- Cost: summary size ≤ 64 members; reads per refresh ≤ `NODE_BUCKETS × zones` GETs in steady state, plus
  `O(log(keepers / 64))` once after the cell grows. Constant in steady state; `HINT_BUCKETS` is retired.

### S7. Draining keepers
- `KeeperHint` gains `state: Active | Draining`. A draining keeper advertises `Draining`, and refuses `Genesis` with
  `SegRefusal::Draining` (definite, nothing created); it keeps serving its existing segments until they roll away.
- `choose` skips `Draining` hints; a stale summary that still says `Active` meets the genesis refusal, which excludes
  the keeper and retries (existing path).
- Server config / admin: a keeper enters draining by config or signal; documented in the operator guide.

### S8. No listings
- Summaries are always written, including empty leaves (a split writes both children; a last member leaving writes
  `Leaf{[]}`); a missing summary is read as empty (or "ascend" per S6). The bucket-prefix LIST fallback and the
  zone `children` listing are removed: a refresh issues GETs only.

### Tests (unrun; S5 test extended)
- 10 vs 1,000 vs 100,000 simulated keepers: summary size ≤ 64, steady-state GETs per refresh equal across sizes, zero
  LISTs; a split observed mid-refresh is followed correctly; a draining keeper is never installed; a stale `Active`
  summary for a draining keeper ends in a refused genesis and a retry on another keeper.

### RTDB delta
- Hint paths gain the `b<prefix>` bucket naming; `HINT_BUCKETS` / `NodeConfig.hint_buckets` / `HintConfig.buckets`
  are removed. `KeeperHint` gains `state`; `SegRefusal` gains `Draining`. `HintStore::children` is removed.
  Itemized in [CRATE-GRAPH §10.9](../CRATE-GRAPH.md) "SCALE-v1.1 delta": also `HintStore::get_prefix`, the proto
  bucket API (`HintBucket`, `BucketSummary`), `NodeConfig.zones`, `Candidate.state`, server `Config.draining`.
- `LogConfig` now declares `witness_reuse` (default `WITNESS_REUSE`, set by `NodeConfig.witness_reuse_ms`): `LogConfig::new`
  and the clock read it but the struct lacked it, so the crate did not compile (found by RTDB's re-pin).
- Member address lookup (found by RTDB's re-pin): a node resolved only the keepers of its own leaves, so it could not
  reach a member of a segment another node placed (failover reads, fences, repair). `HintDiscovery::with_lookup`
  (`MemberLookup`, `resolve_member`) now resolves an unknown member by one GET of its hint object at the zone's cached
  depth, or the walk to `h(keeper)`'s leaf (`law::member_lookup`, at most `law::MEMBER_LOOKUP_READS` GETs per zone),
  cached until the hint expires. RTDB's workaround (one GET of that keeper's hint per zone) is no longer needed.

### Proof tasks (Codex)
- Split preserves membership: every member of a split leaf is in exactly one child.
- Descent terminates and finds the leaf for `t` (bounded by hash width).
- `choose` never returns a `Draining` hint; a `Draining` genesis refusal is definite.


### W4d discovery configuration

A node uses `Discovery::Static` with its configured keeper list or
`Discovery::Hints { zones, buckets }` with an explicit zone list and a
positive number of hash points per zone. The directory owns the refresh
budget and the member lookup owns the zone list and shared hint cache.
Each refresh runs for its log's node and teaches the resolver used by all
pool logs sharing the directory.

## Keeper WAL and group commit (audit-2 S8)

Closes findings 4 and 5 of Bijection's RTDB and Logkeeper cell-scale audit 2. A keeper writes versioned,
numbered WAL files and periodically checkpoints changed slots. Each slot image records its covered WAL
generation. The keeper publishes a cut only after every changed image is durable, then removes covered
WAL files. Startup loads the live and retained tombstone images, then streams the remaining WAL frames.
A partially published set of images can be ahead of the cut. Replay skips the covered prefix for each
such slot and still applies keeper-wide retirement-floor updates. Only an incomplete frame in the active
tail can be truncated.

Format 20 stores the opaque plaintext commitment with each ciphertext record in WAL events.
A slot checkpoint retains commitments and signed batch spans for ciphertext removed by trim, so
rebuilding a batch root never requires reopening erased records. Both replay and checkpoint
load refuse a mismatching batch root. WAL `LKSEGW27`, manifest `LKCUT017` and slot `LKSLOT08`
refuse earlier formats. See [HEADS-v1 plaintext commitments](HEADS-v1.md#plaintext-commitments).

Every write window (2 ms) shares one WAL data sync. Mutations decide in order against staged state. The
worker swaps the pending and syncing buffers under the decision mutex, then releases it before writing
or syncing. Requests can decide into the next buffer during the sync. Per-slot tickets span both buffers.
The keeper publishes events to a separate read view after the sync and then releases their replies. Queries,
reads and describes can use the previous durable view while the new group is syncing. Witness files use
their own synchronization. A failed WAL write or sync is latched under the decision mutex before waiting
for checkpoint cleanup. It wakes both buffers' waiters and stops further mutation admission until reopen.

A generation rotates at a group boundary after 64 MiB or every 30 s of pending checkpoint work.
Checkpoint I/O runs in a background worker and visits only slot IDs changed since the preceding cut.
The keeper charges its capacity using an incremental live-slot count. Empty-slot and tombstone
retirement use deadline-ordered indexes on a keeper timer. An idle database with a settled checkpoint
has no recurring slot I/O or replay work during another database's operations. Head resolution on a
missing slot reads only that database's chain. See [HEADS-v1](HEADS-v1.md#keeper-tombstone-retirement).

A writer pipelines its own appends (API-v1 §5.4). It claims batches in call order and sends each member
its batches in position order. It keeps up to `LogConfig::pipeline_depth` of them in flight (default 16,
EG5.1). Successive batches of one segment can therefore share a keeper's write window instead of waiting a
round trip and a head read each. The keeper's decision order is unchanged: each batch is accepted only at
`accepted + 1`, against the staged state. RTDB's group commit sends each commit group as one batch and keeps
several groups in flight.

On startup, a complete active WAL frame that survived an unacknowledged write
is validated during replay. Recovery syncs the active file before exposing any
of its records or advances. A failed sync aborts the open.

## Pool change feed (keeper side)

This is the Logkeeper half of audit-2 finding 2 (C11, RTDB `pool_watch`) and the keeper source for
the round-2 C2 feed. RTDB supplies the ordered, splitting head-feed shards, lifecycle entries,
coalescing, commitment, timestamps, completeness horizons and v8 interval-grant authorization.
Logkeeper supplies verified seal evidence from individual keepers through the authenticated pool scope.

### Feed keys and filtering

A database's immutable `FeedKey` is a lexicographic byte string of up to 64 bytes.
`Heads::birth` writes it from `Birth::feed_key`. A fork supplies its own
key. An RTDB pool move carries the database's original key into the destination adoption. The
database-id placement used by `Heads::{create, adopt}` assigns the big-endian database id. The
persisted `HeadRecord` carries the key through every transition, including cold heads. Every new
`SegmentGenesis` copies it. The segment header and id bind it, and every batch seal signs that id.

`PoolFeed::advances(keeper, &scope, intervals, limit)` accepts one to 16 `AdvanceInterval` values
and returns one `AdvancePage` per interval in request order. Each interval is lexicographic
`[start, end)` with `None` as an unbounded end. The scope and ordered key index let the keeper seek
only into those intervals. Each feed-key shard has its own sequence index, so the seek skips entries at
or below its cursor. Each page contains up to 128 entries. No path lists databases, reads heads or
ciphertext, accesses the key home or writes on a feed poll.

### Retention and resumption

An Append that adds held records, or a valid Beacon or duplicate Append that raises the keeper's
commit watermark, contributes one original writer-signed `BatchSeal`. Idle beacons, unchanged retries,
repair and head transitions contribute zero. A keeper assigns a sequence within the advance's scope
and indexes retention by the complete feed key in that scope. Each shard retains 60 seconds of
timestamped observations, subject to a 64 MiB charge cap that evicts its oldest entries under pressure.
The keeper maintains one deadline per shard. A shard emptied by byte pressure keeps its exact floor
until the last observation reaches the retention deadline. An empty shard past that deadline leaves
the live index and its last discarded sequence joins the scope's retirement watermark by `max`.
The watermark also bounds the next assigned sequence, including after the scope loses its last shard.

The segmented WAL stores the advance's sequence and time alongside the signed seal, genesis and
segment change. The checkpoint manifest durably names the feed generation before the first WAL
request, and keeps that generation across ordinary opens. Only changed shards and scope watermarks
are checkpointed. A checkpoint publishes the affected `LKAFLO01` scope watermarks before `LKADV003`
shard images or removal markers, then publishes the `LKCUT017` manifest. The covered removal files
are unlinked after the manifest, including during idle maintenance. Ahead-of-cut markers cover WAL
advances for their own keys only. Slot replay has its own cut.

Startup lists checkpoint files and reads the shard headers and entry indexes. Seals and genesis data
are decoded and verified when a page selects evidence or a checkpoint rewrites retained payloads.
A feed-key prefix index decomposes each interval into disjoint prefixes and boundary keys. Subtree
maxima give the live floor, and each covered prefix seeks past the cursor in sequence order. A page
merges the first entries from those seeks up to the requested limit. Work depends on key width,
ordered index seeks and page size.

The source index uses its durable generation and an exclusive scope-wide offset. A range
gap carries its discard floor, bounded below by the scope retirement watermark. Since
reclamation removes the retired key identities, an offset below that watermark may need
reconciliation even for an interval with no previously discarded entry. A positive-limit
empty read advances to the scope high water. A zero-limit probe leaves its offset unchanged.

Every returned entry carries its genesis. The wire encodes the full genesis at the first occurrence of
each segment in each reply, including resumed replies. Request, page and entry envelopes have reserved
length-delimited extension fields. The client checks interval membership, exact scope, genesis-derived
segment id, keeper membership, seal span and signature before returning the reply. A watcher checks the
authorized head or its saved database cut before using this evidence. Within one segment,
`SealAdvance::links_onto` checks the previous position and digest, or a re-signature at the same end
with a higher commit. Dedupe evidence across keeper streams and reconcile missing links, segment
transitions or conflicting seals against the database's authoritative history. A lagging keeper can
report an advancing commit before it holds the corresponding batch. Existing HEADS-v1 quorum rules
establish commitment.

### Source WAL outbox

`SegmentStore::advance_outbox` reads retained observations for a stream range from the published
WAL index. It returns the original acceptance timestamp, the writer seal and genesis, and an
exclusive position bound to the source keeper, its durable incarnation and the stream range.
The offset is the scope-wide WAL sequence and can be sparse in the selected range. A
positive-limit empty page advances to the published scope high-water mark. A gap carries the
same indexed interval or reclaimed scope floor as the local feed. The reader selects a bounded
page under the publication lock and loads any checkpoint payloads after releasing the lock.
Retry a load error from the same position.

`LKADV003` retains both the original acceptance time and the monotone per-key time used for
retention, including through wall-clock rollback and checkpoint compaction.

`SegmentStore::source_advances` assigns contiguous source sequences within each stream range
after the corresponding segment WAL records sync. It writes bounded `LKSRP005` assignment
pages and then a `LKSRC005` head for that stream and incarnation. The head bounds every replay
and persists the numbered retention floor before old pages are removed. A prefix lost before
numbering reserves a gap position. Source WAL work takes place outside Append admission and
publication. The keeper opens `LKCUT017` manifests and requires their source WAL directory.

`SegmentStore::sample_source_cut` samples the scope's decided WAL high-water mark and clock
time. The forwarder can keep that cut while it drains streams in the scope, even as newer
batches arrive. `SegmentStore::source_watermark` accepts a cut from the same scope and source
incarnation and returns a promise only when the caller's numbered tail covers it.
The source head publishes the promise durably, and assignments made after it take at
least that timestamp. Every assignment records its timestamp so that a later retry
keeps it, including after clock rollback. The segment WAL outbox retains the original
acceptance timestamp.

### Owner-addressed advance streams (audit-4 B4; design, not built)

Status: design ruled 2026-12-05 by the design partner. Logkeeper's PoolFeed read and stream
tail use the owner-addressed wire. A selection over feed-key shards calls only those shards'
owners. The RTDB routing and serving schedule remain separate integration work.

The keeper's owner state implements indexed pages, checkpoint reconstruction and the one-page
translation. Its `LKAOWN10` journal binds the stream, owner and generation. An atomically replaced
snapshot keeps the retained entries, exact floors, durable checkpoints and source progress.
Opening a journal reads its snapshot and tail. The journal refuses earlier versions.
The serving process uses an index of due journals to reclaim expired keys and rewrite each
snapshot when the tail has grown enough to pay for rewriting it.
The keeper accepts backfill registrations, source forwards, watermarks and checkpoint replicas
over its authenticated segment transport. The same-cell keeper certificate binds each mutation
to the source or checkpoint issuer, and the reply acknowledges the durable position.
`AdvanceForwarder` drives a bounded source turn for each ranked owner independently. It numbers
the retained prefix through a sampled cut, resumes from the owner's durable source position, and
delivers the time promise after that owner acknowledges all covered entries.
Checkpoint turns seek the next synced link in the issuer's chain independently for each replica.
The keeper schedules source turns from its synced WAL index and checkpoint turns from its synced owner
journal. The signed view activates its ranges, and each target owner has independent delivery and retry
state. WAL evidence in a pool discovered at runtime starts that pool's local membership follower.
The journal schedules local checkpoints and expires superseded runs only after
the successor full base has been retained for the observation window. A replica
translates an origin cursor from the empty prefix. A nonzero cursor whose
issuer history has not arrived returns Busy and requests catchup.

**Keeper-floor replay (R1b-2).**
The owner journal records compact writer selections independently of live-feed and segment retention, in a bounded window of 131,072 owner positions per range.
Its snapshot retains the replay floor, source offsets and each remaining selection.
The segment wire at `0xDF` resolves the exact source vector of a cursor at its issuer and reads selected writers within two vectors at a ranked owner.
A source is identified by its keeper and lease incarnation, with offsets local to the logical range birth.
The live feed can resume from that exact vector and preserves it when owner order changes.
A closed predecessor exposes its certified tail even when the current view watermarks belong to its successors.
Each replay page checks coverage of the original span before seeking the next position.
A removed prefix or a source backfill gap refuses a span that intersects it.
At the coordinated cutover, drain and stop the old keeper feed, recreate the derived owner and source feed state, and establish fresh sampled client baselines before admitting feed reads.

**Held tail read (RTDB pass C T29).**
A pool reader waits for a range to advance with one held read at the owner, never by polling.
`PoolFeed::await_advance(view, cursor, bound)` sends `OwnerRequest::Tail` to `cursor.owner`
with an `OwnerHold` carrying the cursor's generation and sequence and a bound of at most
`MAX_ADVANCE_HOLD_MS` (20 s). The client serves a longer bound as successive holds.
The owner answers `OwnerReply::Tail(tail)` once its tail passes the cursor, either with a later
sequence in the same generation or with another generation. It answers at once when the range is closed, because the
final tail and its successors are then readable. Otherwise it answers `OwnerReply::Elapsed`
when the bound runs out. The client returns `HeldAdvance::Advanced { tail }` or
`HeldAdvance::Elapsed`. There is one position read, and the hold is optional.
Authorization, the view check and the refusals are the unheld read's. A bound over the maximum, or a cursor
ahead of the owner's tail, is refused as `Malformed`.

The owner admits a waiter under the stream's journal lock, after reading a tail that does not pass it.
Every journal operation publishes the tail under that lock, and this wakes exactly the waiters it passes.
A closed range, a failed journal, a view change in the scope (an owner may have moved) and the end of
serving wake every waiter concerned. The read then decides again and ends with the unheld read's answer:
the tail, or `SegRefusal::Unavailable` when the keeper no longer owns the range.
Resources are bounded. A keeper holds at most `MAX_HELD_ADVANCES` (4,096) reads, and a connection at most
256. Past either cap, a held read is refused at once with the busy refusal (`SegRefusal::Unavailable`, the client's
`Refusal::Busy`) and is never queued. A waiter is a fixed size, whatever its wait. The request body's
transport charge is released once the request is decoded. Dropping the call resets its stream, and the
keeper then drops the waiter. A closed connection, or a keeper that stops serving, ends every held read
at once.

**Stream and owners (LKVIEW-v1).** Logkeeper owns both the stream ranges and the membership, in one
view epoch V per (cell, pool); RTDB never tells Logkeeper about its own shards and only asks by
feed-key interval. A stream is `S = (cell, pool, range_id)` with `range_id = (start key, end key or
none, birth V)`. Its owners at view V are `O_V(S)`: the first r = 3 members of V by rendezvous hash of
`range_id`. A reply whose interval spans several ranges returns one cursor per range (the shard field of
`KeeperFeedCursor`). g stays the audit-4 B6 generation. Advisory RTDB split points are declined for now;
if added later they are a contract call, never a storage dependency.
A pool node looks up intersecting ranges and held predecessors through an authenticated keeper
interval lookup. The applied view indexes range starts and directory identities. A lookup
visits only the intersecting leaves and the explicitly held predecessors.

**View chain.** Per (cell, pool) the keeper directory is an object-store chain: deltas
`dir/<cell>/<pool>/v/<V>` written put-if-absent (create-only exclusivity, as UNBORN-FENCE), a head
pointer advanced by CAS, and a full snapshot every 64 deltas. Each delta names V-1 and carries
membership changes, stream-map changes, or both, so a split and a membership change never live on two
counters. The format lives in logkeeper-proto; each delta is signed by the proposing keeper's
certificate key and verified on read. Any member may propose; V is strictly +1 and there is exactly one
delta per V. Keepers follow the head with conditional GETs. There is no RTDB publisher, no keeper-role
grant on RTDB storage and no Terraform change.

The `LKVIEW03` delta covers the scope, predecessor digest, epoch and proposer. Every 64th signed
record includes the resulting full view. The `LKVHEAD3` CAS record names the tip and latest
snapshot by digest. Readers reject unsupported record tags. The first delta opens one range
covering all feed keys. A winning create can be published by a different keeper after a lost CAS
reply or a proposer crash. An established follower applies intervening epochs in order.

**Membership, fencing and flap damping.** A member is (keeper id, incarnation). A keeper joins by
proposing its own add. Its last successful hint renewal t gives a lease deadline t + TTL; a source
assigns `src_seq` under incarnation I only while now + drift < deadline (already-assigned entries may
still be forwarded later). Removal is proposed only after hint absence exceeds deadline + drift + G_rm,
with G_rm = 3 x TTL (30 s at today's 10 s TTL); a completed drain removes immediately; proposers coalesce
every expired member into one delta. A source also stops assigning under I as soon as its follower sees I removed in any applied V, whatever its lease says. A removed keeper never resumes I: it rejoins with a fresh
incarnation and fresh `src_seq`. A flap shorter than G_rm changes nothing; a longer one costs exactly two
deltas. Hints remain load and liveness input only.
The lease record (`LKLEASE1`) binds a renewal to its source's certificate and local WAL generation.
A conditional fence competes with renewal on the same object. A directory join carries its epoch in
its new incarnation, and removal requires that incarnation's fence. Joining keepers configure the
Logkeeper directory store, assigned pools, and the common drift margin in `advance_directory`.
The keeper uses a monotonic deadline alongside the wall-clock check for source numbering. A new
incarnation uses a separate source WAL, and a completed drain can sign an immediate fence after its
outbox is delivered. Keepers probe their membership successor in steady state and check the rest
of the view only after confirming an expired lease, to coalesce removals.
The local `LKSLEAS1` record names the last activated incarnation for a scope and its WAL
generation. The keeper syncs this record before granting numbering authority. A reopened keeper
keeps it inactive while following the directory. Applying a view that excludes it revokes it
before publication. If the view still contains it, numbering requires a fresh successful renewal.

**Owner readiness.** An owner serves a non-`Busy` page for S at V only when it holds a forwarded
watermark from every incarnation in members(V); `complete_through` is the minimum over members(V). Stale
views (a source forwarding at an older V, a client reading at a newer V) cost `Busy`, never a skip. A
removed incarnation leaves the minimum at its removal V. This is safe because every replica that
durably accepted an advance forwards it from its own WAL outbox, and an acknowledgement needs a write
quorum, so a live member forwards each of a dead keeper's acknowledged advances (MEM-COVER).
Applying a route starts watermark delivery for that view even on an idle WAL. A failed
delivery starts again with a fresh cut. A draining source keeps its final cut fixed.
When a read finds the current owner cold, the owner queues a bounded catchup
request to the view's members. The authenticated request wakes each source
lane for that owner. A new journal generation also restarts checkpoint replay
and replays the split or merge markers and closure messages. Reads still
require the usual watermarks, checkpoint history and closure evidence.

**Split and merge.** An owner proposes them from the advance rate it observes: split above high water
sustained for W; merge when both siblings stay below low water for 4W; a range lives at least 4W. On
applying V+1 each source writes a durable boundary marker into its sub-stream for each predecessor
range (an ordinary `src_seq` entry forwarded to predecessor and successor owners) and then numbers each
successor sub-stream from 1 under (incarnation, successor). Per source, every entry is at or before its
marker (predecessor) or after it (successor): no skip, no duplicate across the split. A predecessor
closes once it holds the marker for every incarnation in the current view born by V+1. A removed
incarnation's marker cannot substitute for a current member's marker. Its
pages then end with a terminal `Successors { ranges, start cursors }`. A successor owner is `Busy` for a
source until it holds that source's predecessor markers. For a merge, a client holding several
predecessor cursors starts the successor only after every one has returned its terminal page; a client
whose interval touches one predecessor reads the successor filtered by interval. q0 translation is
unchanged: it is per range, and markers are ordinary entries under `V_s`. Predecessors are retained for
the normal window after closure. The ordinary retention floors govern `CursorExpired`, including
after old owner routes leave grace. The signed snapshot carries the range boundaries
needed by reopened followers. Each source records its split or merge cut in a
`LKBOUND1` file before assigning successor entries. The owner journal persists
markers and the terminal cursors. The owner's rate policy currently samples
one-second buckets, with W of 30 seconds, high water above 256 forwarded
observations per second, and low water below 64. An owner considers a sibling
merge through its ranked owners and indexes rate deadlines by range.

**Ingest.** A segment keeper that durably accepts an advance treats its existing WAL record as an
outbox and forwards the advance to every owner of the stream holding its feed key. Forwarding is
idempotent by (segment id, end, commit) and never delays the Append acknowledgement. Each owner durably
records, per source keeper, that source's forwarded watermark (its local advance sequence and time).
Every owner ingests from every source independently, so each owner's stream is complete on its own; no
consensus among owners is needed.

**Read.** `PoolFeed::advances(S, cursor, intervals, limit)` goes to one owner. A selection costs
O(owners of its shards), independent of the keeper count. Each page returns `complete_through`: the
minimum, over sources, of each source's forwarded-watermark time at that owner.

**Sequences.** Each source keeper numbers its own advances for S with `src_seq`, strictly increasing
per (source keeper incarnation, S) and durable in the source's WAL. A keeper that restarts with lost
state, or rejoins, gets a new incarnation id. Every entry carries its source identity
`(source incarnation, src_seq)`. Owners keep each source's entries as an ordered sub-stream and never
renumber them. A page never advances a source past a gap in the owner's copy of that sub-stream: a
lagging forward stops that source at the gap, so nothing is skipped. Each owner also numbers its stream with an owner sequence `seq`,
strictly increasing per (owner, S, g), durable in the owner's WAL and checkpoint, never reused.

**Cursor.** `{ S, g, owner, seq }`: small and constant in size. In steady state a client reads from the
same owner, and a page from the issuing owner returns exactly the entries in (seq, last].

**Replicated checkpoints.** Each owner records, every second or every 256 entries, a checkpoint
`seq <-> V_seq`, where V maps each source incarnation to the highest `src_seq` inside its prefix through
seq, and replicates each checkpoint to the other owners of S. Checkpoints are delta-encoded: each one
records only the sources whose `src_seq` changed since the owner's previous checkpoint, with a full
checkpoint every 64 deltas. The cost is O(sources active in the interval), paid once per owner, never
per cursor or per poll. (A split trigger on retained source count was considered and declined: a range
cannot split below one feed key, and it would couple RTDB's shard topology to keeper placement.)

**Translation.** Owner B given a cursor `{A, g, p}` translates once, at its own minimum
first-undelivered position. (1) Take A's greatest checkpoint s <= p, giving `V_s` (reconstructed by
replaying from the nearest full checkpoint through the deltas). (2) Compute
`q0 = min over sources of Bseq(src, V_s[src] + 1)`, B's own position of each source's first entry
above `V_s`: O(sources) index lookups, once per switch. If B lacks such an entry below its backfill
floor, refuse with `Busy`. (3) The translated page serves, in B order from q0, exactly the entries with
`src_seq > V_s[src]` (those at or below `V_s` were delivered by A) and returns the plain cursor
`{B, g, q}`. (4) Later pages are ordinary B pages after q; no transitional cursor exists. Every B entry
at or below q is either below q0 (so at or below `V_s`, delivered by A), served on the translated page,
or filtered there as at or below `V_s`: q is a clean position, and nothing is skipped. Entries can be
delivered twice: A's prefix (s, p], at most one A checkpoint interval, and B entries after q at or below
`V_s`, bounded per source by the forwarding skew between A and B (the forwarding retry deadline times
the source's advance rate). This duplicate bound is a cost with a measurement, not a safety property.
The client treats a repeated entry as a no-op by the existing (segment, end, commit) identity and
`SealAdvance::links_onto`; it keeps no per-source high-water state. Aligned checkpoints are an
optional optimization. If B holds no checkpoint of A at or below p, the
cursor is older than A's oldest retained checkpoint: a real retention gap, so
`CursorExpired { floor }` for the queried (S, interval) only. A cursor below B's backfill floor
expires only when it is a real retention gap on every live owner.

**Hand-off.** A new owner of S at view V backfills each source's retained sub-stream and records a
per-source backfill floor; it answers `Busy` until it holds a forwarded watermark from every member of V
and, for a cursor below a source's backfill floor, until that source's backfill completes. The old
owner keeps serving until V plus a grace period.
Owner reads bind the caller's view, and a keeper serves only the ranked ranges for that view.
The journal indexes durable watermarks by view and returns `Busy` until the expected membership
has finished backfill for that epoch. A newer watermark preserves the older view's readiness during
the grace period. A real source retention gap invalidates that source's view certificates. A prior owner can relay owned or replicated checkpoint
history to a newly ranked owner during the grace period. A late full checkpoint alone is no proof
an earlier cursor expired. A pruned predecessor or an authenticated retirement floor is required.

**Client rule.** Read from the same owner. On owner loss or `Busy`, send the same cursor to the next live
owner in `O_E(S)`. Reconcile the interval from RTDB's head feed only on a `CursorExpired` that every
live owner agrees on. A membership change or an owner crash therefore expires nothing (RTDB owner's
scale condition).

**Interactions.** Removing an empty range (audit-4 B6) keeps the last discarded owner `seq` and each
source's last discarded `src_seq` as floors, or bumps g; no sequence restarts within its generation or
incarnation. The retention and per-interval discard floors above (AUDIT3-S1) apply per source sub-stream.
Range splits and merges follow the view chain above, never RTDB's head-feed shards.

**Adapter surface.** The owner cursor changes RTDB's `KeeperFeedCursor` on the adapter surface;
Bijection gets a proto relay when it lands.

**RTDB side.** Delete the pool feed's 5 s idle recheck that asks every keeper (audit-5): owner-addressed streams make it redundant. Polling and `feed_position` address `O_E(shard)` and persist the per-owner cursor. The
audit-4 B5 summary cache stays the wake filter. Obligations: PROOF-TASKS `POOLFEED-OWNER-*`.

## S14. Multiplexed keeper transport

A node opens one TLS connection on demand for each keeper it calls. It adds
a second when concurrent bytes on the first fill a connection window and
then sends new calls to the less loaded connection while the first is busy.
Connections carry independent HTTP/2 streams. A read or durable decision on
one stream can finish after a later stream's reply. The authenticated TLS
caller is the caller on every stream.

Each keeper process shares inbound and outbound byte budgets across its
connections. It charges the declared request length, with a floor for
per-stream work, before accepting a body for execution. The charge follows
the blocking decision even if the caller disconnects. The reply encoder
counts its canonical bytes before obtaining a separate outbound reservation.
Queued DATA retains that reservation until the buffer is released. Admission
exhaustion resets the affected stream. The keeper's idle deadline closes
connections with no active streams, and the node retires their pool entries
on connection completion. Certificate renewal drains in-flight calls on
the old connections.

Connection selection checks at most two sockets for the requested keeper.
Byte admission uses two shared counters and idle expiry is per connection.
Each remains independent of the total nodes, keepers and tenants.

Transport format 3 negotiates `logkeeper/kernel/3`. Deploy the node and keeper
revisions together. The canonical segment and keeper persistence encodings
continue at their existing versions.
