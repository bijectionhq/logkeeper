# Logkeeper implementation (r4)

2026-12-03. This file describes how the code implements
`SPEC-r4-authority.md` (SPEC r4) and `CONTRACT.md` (revision 5). Phase 2
deleted the rev-3 implementation: the Paxos segment kernel, claim/release
and tenures, signed time, the steward and custody, the roster as an
authority, the reconcilers, `extend` and the archive tier. That code and its
lane plan are in git history before `fe21f682`.

## 1. Crates and modules

| Path | What |
| --- | --- |
| `contract/src/next/log/mod.rs` | The contract: ids, `SegmentGenesis`, `Head`, `HeadRecord`, `Next`, `Query`, `Page`, `BatchSeal`, `SignedFenced`/`FenceCertificate`/`SealedEnd`, chain and leaf digests, `TimeWitness`/`Appended`, `LogError`, `Fresh`, `Feed`, `trait LogApi`, `drop_admitted`, `feed_via` |
| `contract/src/next/log/keys.rs` | `Signer`, `verify_signature` (Ed25519), `test_fence_signer` |
| `contract/src/next/log/reference.rs` | `MemoryLog`: the reference implementation |
| `contract/src/conformance/{log,log_history}.rs` | The conformance suite and the r4 history recorder, export and checker |
| `contract/replay` | `contract-check`: checks a JSONL export (separate crate) |
| `contract/src/next/mod.rs` | `Record`, `Lsn`, ids, scopes, `ForkBasis` |
| `history/src/proof.rs` | `journal-history`: r4 history proofs (`InclusionProof`, its format and verifier, CONTRACT §8) |
| `history/src/kernel.rs` | The transport's `Caller` and `Role` |
| `src/stream/log/mod.rs` | `Log`: the client (seal, admit, writer lanes, append, beacons, query, fresh, read, repair, feed, trim, drop) |
| `src/stream/log/keeper.rs` | `Segments`: the keeper state machine (pure `step`, events, replay, expiry) |
| `src/stream/log/{wire,store}.rs` | Segment wire codec; the keeper's durable segment WAL, sealed at rest |
| `contract/src/epoch.rs` | `EpochKeys`, `EpochScope`, `EpochKey`, `Key32`, `EpochKeyError`: the key home as a keeper sees it (CONTRACT §7) |
| `src/stream/log/epoch.rs` | Re-exports `journal_contract::epoch`; `MemoryEpochKeys`, `LocalEpochKeys` (development only), `DomainEpochKeys` (a keeper's cell onto the key home's domain), `EpochCache`, `SealKey` |
| `keyhome` | The key home (moved from RTDB at `626e569479`, `keyhome/README.md`): `KeyHome` over two key buckets, `KeyHomeEpochKeys`, lineage keys and keyrings, `Kms` with `AwsKms` (feature `aws`), `FileKms` and `MemoryKms`, `ObjectStoreBucket` (feature `object-store`); feature `logkeeper` implements `EpochKeys` |
| `src/stream/log/admission.rs` | `Admission`: rate and in-flight pacing (L9) |
| `src/stream/log/hints.rs` | `KeeperHint`, `HintStore` (`S3Hints`, `MemoryHints`), `keeper_set`, `DayManifest`, `TrimFloors`, `Retirement` and `retire`, `forget_admitted`, `Advertiser` |
| `src/stream/log/identity.rs` | `IdentitySigner`, `IdentityVerifier::verify_identity`, `IdentitySignature`, `TestIdentities`: a keeper's CA-bound identity key as a signer |
| `src/stream/log/recovery.rs` | `ResealQueue`, `Log::reseal_paced` (zone loss) |
| `src/stream/log/{port,net,memory}.rs` | `KeeperPort` and its mTLS (`net`) and in-process (`memory`, with faults) implementations |
| `src/stream/log/register.rs` | `RegisterStore`: S3 conditional-put head registers, in-memory for tests |
| `src/stream/log/node.rs` | `NodeConfig`: a node's configuration, `connect()` |
| `src/stream/transport.rs` | mTLS (`NodeIdentity`, renewal), the keeper `Config` and `serve` |
| `src/stream/kwire` | Keeper frames (`LKW1`, length, CRC32, continuations) carrying one `Segment` message each way |
| `src/stream/{durability,metrics}.rs` | `SyncMode` and full sync; Prometheus text |

## 2. Keeper

- **State.** Per segment, the keeper keeps a `Live` slot or a `Tombstone`.
  `Live` holds:
  - the genesis;
  - records `(floor, accepted]` with their chain digests;
  - the writer's seals of batches ending in `(floor, accepted]`;
  - `fenced`, `commit`, `last_masking` and `last_heard`;
  - each record's epoch (the keeper's day when it stored it) and a count
    of records per epoch;
  - `tip` (the newest seal) and `signed` (the highest verified commit).

  `Tombstone{accepted, chain, floor}` answers `Fenced` with that end,
  signed when it kept the chain there, and keeps the segment's newest
  writer-signed trim (with its genesis) so it is still published. A drop
  itself covers nothing.
- **Trims.** `Trim{segment, through, seal}`: the writer's optional
  `TrimSeal` at or below `through` is verified (segment key; chain where
  this keeper holds that position) or the trim is refused `Forged`; the
  newest is kept per segment, persisted in `Trimmed`, replayed, and
  published. Without a seal the trim is local only. `Log::trim` signs at
  the last batch end at or below `through` (the writer keeps
  `(last, chain)` of its untrimmed batches, at most 65 536), when this
  process still writes the segment.
- **Floors of dead writers.** `Floor{segment, seal: FloorSeal}`, from
  anyone in scope, carries a `FloorSeal{through, chain, proof}`:
  - `Writer(signature)`: the writer's `TrimSeal` (what `Trim` carries);
  - `Successor{walk, signature, signed_at_ms, identity}`: after its own
    trim, `Log::trim` walks the segment's predecessors (once per writer,
    at most 16 links, until a root, an empty predecessor or one no member
    holds) and sends each whose recorded end is at or below `through` a
    floor at that end: the `TrimSeal` message under the successor's
    segment key, co-signed with the node identity (`Log::set_identity`)
    under `"logkeeper/trim-successor/v1\0"`, with the walk (geneses,
    newest first). The keeper checks the signature under `walk[0]`'s
    segment key, the identity against the node `walk[0].writer_node`
    names (node role, the segment's `{cell, pool}`), and that each
    genesis's `Predecessor::Segment` names the next by id in the same
    database with a quorum fence certificate admitting its end, the last
    naming this segment at exactly `through` with `chain`. It does not
    read the head;
  - `Node{node, signed_at_ms, basis, signature}`: `Log::seal_floor(db)`
    reads the head; for `Cold`, or `End` with a root or a declared loss,
    whose `RootBasis` checks (`Head::check_basis`) and is
    `Segment{segment, end, ..}` (or `Lost`, at `base − 1`), it signs with
    the node identity under `"logkeeper/trim-node/v1\0"` over `segment ‖
    through ‖ chain ‖ signed_at_ms` and sends the basis along. The keeper
    takes it only at exactly the basis's end, on the segment the basis
    names (`RootBasis::names`), with the basis checking at `through` and
    `chain`.

  - `Parked{signature, basis}`: a writer that parks (or ends with a
    root) signs, right after its CAS, under its segment key over
    `"logkeeper/trim-parked/v1\0" ‖ segment ‖ through ‖ chain`, with the
    winning head's basis, checked as for `Node`.

  Every proof but `Writer` proves the segment sealed at `through`
  (`FloorSeal::seals`); a sealing floor replaces a held ordinary one and
  is never replaced. A verified floor newer than the one held is kept, persisted in
  `Trimmed`, published, and trims the keeper through it; anything else is
  refused `Forged`.
- **Requests** (`SegRequest`): `Genesis`, `Append{segment, at, records,
  seal}`, `Beacon{segment, seal}`, `Fence`, `Query`, `Read`, `Describe`,
  `Repair{segment, at, records, seals}`, `Trim`, `Drop`.
- **Admission.**
  - Appends and beacons come only from the genesis writer's key, with a
    seal that verifies under `segment_key` over the chain.
  - Repairs are accepted only up to the highest verified seal that covers
    them (`Forged` otherwise).
  - A non-writer fence needs `q` of writer silence at this keeper.
  - A `Fenced` reply carries the keeper's `SignedFenced{keeper, accepted,
    chain, at_ms}` under its CA-bound identity (`Segments::with_identity`,
    the keeper's `NodeIdentity`; context `"logkeeper/fenced/v1\0"`), the
    chain being the keeper's chain digest at `accepted` and `at_ms` its wall
    clock. A keeper without an identity answers unsigned, and its reply
    counts toward no certificate.
  - A `Genesis` is refused (`Forged`) unless its predecessor holds
    (`keeper::predecessor_holds`, SPEC r4 §3.2): a `Segment` link's fence
    certificate is a CA-signed quorum's at its `end` and `chain`, checked
    against the old floor `base − 1` the link names (and the link is
    contiguous: `base − 1 ≤ end`, unsealed only when empty), a
    `Root`'s basis admits it. The verifier is `Segments::with_verifier`
    (`StoreSettings.verifier`, the keeper's `CaIdentityVerifier`).
  - Every caller must be in the database's `{cell, pool}`.
- **Witnessed time.** `Accepted` carries the keeper's wall clock
  (`witnessed_us`). The clock is read once per decision. Nothing branches on
  it.
- **Expiry** (SPEC r4 §5.5). A segment created empty and still empty after
  the expiry period becomes a tombstone (`Event::Dropped`).
  - The sweep runs at the front of a queue of empty geneses, so its cost
    follows geneses.
  - An append or beacon to a tombstone is refused with `Expired`. A late
    genesis is refused with `Fenced`.
  - The period is set by `segment_expiry_secs`: default 6 h, at least
    60 × `q`.
- **Durability.** `SegmentStore` appends each decision's events, framed
  as length, CRC32 and body, to `segments.wal`. It then flushes in the
  process's `SyncMode` before it answers.
  - On Apple platforms the default flush is `F_FULLFSYNC`.
  - The directory is synced when the file is created.
  - Replay stops at a torn last frame. A checksum failure anywhere else is
    corruption.
- **At rest** (SPEC r4 §2.9). Record bytes never reach the WAL in clear.
  - An `Accepted` event is written as `SealedAccepted`: ChaCha20-Poly1305
    with a random 96-bit nonce, under `SealKey = HKDF-SHA256(salt
    "logkeeper/wal/seal/v1", epoch key; info keeper ‖ cell ‖ pool ‖ day)`.
    The AAD is `"logkeeper/wal/records/v1\0" ‖ segment ‖ first position ‖
    day ‖ count ‖ masking bits`. Positions, masking bits, seals and the day
    stay in clear.
  - The day is `floor(wall µs / 86 400 s)` of the keeper's own clock,
    folded monotonic (never below a day it used, nor below the newest day
    in the WAL). Clients never supply it.
  - Keys come from an `EpochCache`: one `epoch_key` call per
    `(scope, day)` per process, shared by concurrent callers, kept at most
    `min(L_key, valid_for)` from the call (`L_key` is 30 s; `valid_for` is
    what the key home has left of its own lease of the key), paced by an `Admission` (50/s, 4 in flight), `Busy`
    retried. Through a key home outage the keeper seals under yesterday's
    cached key; without either, the request answers nothing (the writer
    retries).
  - Replay asks for each `(scope, day)` the WAL names, once. A punctured
    day replays without bytes: the chain is known at each batch's end (its
    seal) and at a trim floor (`Trimmed` carries it). Reads of such records
    refuse `Punctured{day}`. A sealed entry that does not authenticate
    refuses to open. A key home that is unavailable at open refuses to
    open.
  - `revalidate` (every `L_key`) re-asks for held epochs whose lease
    lapsed and drops the plaintext of a forgotten one from memory.
- **What an incarnation vouches for** (`store::Vouch`, persisted in
  `epochs.state` beside the WAL and lost with it):
  - `incarnation`: random, drawn when the WAL starts afresh;
  - `born`: the first day the keeper, in any incarnation, may have held a
    record of. Carried over from the keeper's previous hint;
  - `since`: the first day this incarnation vouches for. A fresh store
    starts at today. If the hint already under its id names another
    incarnation (it restarted empty), `since` becomes tomorrow. The store
    never seals under a day before `since`, and before it the keeper is
    `unknown`, never `none`. A WAL kept without its state file is treated
    the same way;
  - `announced`: its hint (with these) was published. With `Config.hints`
    (`StoreSettings::announce_first`) no record is stored before;
  - `closed`: days at or below are closed (never sealed under again). The
    store's day never falls to a closed day, across restarts too;
  - `published`: the manifests of `[since, published]` are out.
- **Skew is liveness only.** The keeper's day is `max(its clock's day,
  newest day in the WAL, since, closed + 1, newest forgotten day + 1)`.
  It learns forgotten days from the hints (`forgotten`) and from its own
  forgets. A `Punctured` answer for the day it is about to seal under
  moves it past that day (up to 64 steps); it never re-creates a key. The
  rollover fallback (yesterday's cached key) is used only for a day not
  closed and not before `since`. A key looked up before its day closed is
  refused at the decision (the caller retries).
- **Forgetting epochs** (gated on coverage, not liveness). With
  `Config.hints`, an `Advertiser` round every `ttl/3`:
  1. lists the cell's hints and learns the newest forgotten day; before
     this incarnation's first hint, carries `born` over from the previous
     hint and moves `since` past a restart (`prepare_announce`);
  2. closes every day at least two old (`close_days`, persisted first) and
     publishes, signed with its identity (`identity::IdentitySigner`),
     its day manifest for each closed day from `since` on
     (`Segments::manifest`: per segment of the cell, the highest position
     held of the day), and again for an open day whose manifest shrank
     (trims, drops) since this process published it; at most 64 per
     round;
  3. reads the manifests of its open days (days it sealed under and has
     not forgotten) and publishes its trim floors (`Segments::floors`:
     the newest floor seal per segment, with its genesis), compacted: a
     floor is kept until every day it covers is forgotten (the days this
     keeper stored the segment under, and those of the open-day
     manifests that name it; forgetting is cell-wide, so a day this
     keeper sealed under is forgotten exactly when it is no longer open
     here). Each floor comes from the WAL, so it is durable before it
     is published;
  4. publishes its hint (born, since, incarnation, forgotten), then marks
     the store announced;
  5. for each day it sealed under, holds none of, and is at least two days
     old (`forget_candidates`): reads that day's manifests, every floor
     and every retirement, and forgets the day when
     `hints::forget_admitted` holds.

  `forget_admitted(view, scope, day)` (the K8 law: forget only when a
  coverage manifest exists) holds when some hint exists, every keeper with
  a hint whose `born ≤ day` has a manifest of the day in its slot whose
  identity signature verifies against that keeper's certificate
  (`IdentityVerifier::verify_identity`: chain to the cell CA at the
  manifest's `signed_at_ms`, keeper role, the slot's node id) or a
  retirement through it, and every entry of `scope.pool` in those
  manifests (of keepers not retired through the day) is covered by some
  keeper's floor whose `FloorSeal` verifies against the published
  genesis (`FloorSeal::verifies`, above), at or past its position, or
  by one that proves the segment sealed (`rules::entry_covered(floor,
  sealed, held)`: T1(c), nothing above a sealed end was committed, so a
  minority member's copies above `E` are covered; a writer's ordinary
  trim never is). A retirement is void while a live
  hint of its keeper has `since ≤ through`. Expired hints block like live
  ones.
- **Identity seam** (`stream::log::identity`). `IdentitySigner` signs
  `context ‖ message` and returns an `IdentitySignature{chain, scheme,
  signature}`; `IdentityVerifier::verify_identity(keeper, at_ms, context,
  message, signature)` checks it. `transport::NodeIdentity` implements
  the signer with its TLS private key (first of Ed25519, ECDSA P-256,
  P-384, RSA-PSS it supports); `transport::CaIdentityVerifier`
  (`NodeIdentity::identity_verifier()`) implements the verifier over the
  CA roots. `TestIdentities` is an Ed25519 stand-in.
  `IdentityVerifier::verify_node(node, cell, pool, at_ms, context,
  message, signature)` is the same check for a node-role certificate
  scoped to `{cell, pool}` (successor and node floors); its default
  trusts no node.
  Without hints a keeper never forgets an epoch, and keepers that
  advertise do not see it: a cell's keepers all advertise or none does.
- **Retiring a keeper** whose disk is gone: `logkeeper retire --bucket
  s3://B --cell C --keeper UUID --through DAY|all --evidence TEXT`
  (`hints::retire`) publishes a `Retirement` at `retire/<cell>/<keeper>`,
  outside `keeper/`: the operator role writes it, the keeper role cannot,
  and the gate reads retirements only there. `--through` is the day
  before the keeper restarted empty, or `all` for one gone for good. It is
  refused without evidence, or while the keeper's live hint vouches for a
  day at or below `through`.
- **Serving.** The keeper `Config` (JSON) has these fields: `keeper`,
  `listen`, `metrics_listen`, `data`, `zone`, `certificate`, `private_key`,
  `ca`, `sync_mode`, `quiet_ms`, `capacity`, `segment_expiry_secs`,
  `epoch_keys` and `hints{cell, bucket, advertise, ttl_secs}`. Fence replies
  are signed with the keeper's TLS identity (`certificate`, `private_key`);
  `fence_key` and `<data>/fence.key` are gone, and a config naming
  `fence_key` is refused (unknown field). `serve` opens `data/segments` and answers
  `Request::Segment` only.
  `serve` builds the epoch keys from `epoch_keys` and runs
  `serve_with_keys` with them; a config without `epoch_keys` is refused.
- **Key home** (`epoch_keys`, `transport::EpochKeysConfig`). One of:
  - `{"key_home": {...}}`, production: the storage domain's key home, with
    the fields of the RTDB Terraform output `multi_logkeeper`:
    `key_home_domain`, `primary_bucket_name`, `secondary_bucket_name`,
    `key_prefix`, `kms_key_arn`, `kms_replica_arn`. The keeper checks that
    `key_prefix` is `keys/<key_home_domain>/logkeeper/`, that the buckets
    differ and that both ARNs are KMS key ARNs naming the same `key/<id>`.
    It opens `keyhome::KeyHome` over two `ObjectStoreBucket`s (the primary
    in `kms_key_arn`'s region, the secondary in `kms_replica_arn`'s,
    declared unversioned) and serves `keyhome::KeyHomeEpochKeys` with
    `AwsKms` under the domain's encryption context: it wraps under
    `kms_key_arn` and unwraps there, falling back to `kms_replica_arn`
    (the same ciphertext and context) only when the primary is
    unavailable, never on an access or integrity refusal. Needs
    the `key-home` feature (release builds use `--all-features`); without
    it the config is refused.
  - `{"local_dev": DIR}`, development only: `LocalEpochKeys` in a
    directory that must not be under `data` (keys on the host: not L6).
    The bare-path form of earlier configs is refused.

  The key home keeps each cell's epoch keys under its domain
  (`keys/<domain>/logkeeper/<cell>/<pool>/epoch/<day>`), so cells sharing
  a domain and a pool name never share or co-forget a key.
  `DomainEpochKeys` passes the keeper's own cell (its certificate's
  `urn:logkeeper:cell`) through and refuses every other cell `Invalid`
  before the key home is asked. `SealKey` is derived from
  the cell's scope. `deploy/.../keeper.sh` writes the `key_home` section
  from the deployment's `key_home` (the module's `key_home` variable) and
  refuses to start without it. With `key-home` the keeper's `/metrics`
  exports `keyhome_secondary_repair_stuck_total`
  (`keyhome::metrics::secondary_repair_stuck`): the repairs of a corrupt
  secondary copy the secondary bucket refused.

## 3. Client (`Log`)

- **Seal**, in order:
  1. read the head;
  2. if the head is Hot: fence a quorum and recover `E` (repairing a quorum
     to `E`, from seal-covered records only). The quorum's signed replies
     form the `FenceCertificate`; `E` and its chain must be the
     certificate's (`InvalidFence` otherwise). A declared loss collects the
     answering minority's replies instead. If the head is Cold, its
     `sealed` certificate must admit `through` and `chain`;
  3. `admit`;
  4. prepare `next`: for Hot, choose members by hash, one per zone
     (`KeeperSet::choose` over `Log::set_keepers`, fed from keeper hints),
     generate the segment key and write the genesis to every member. One
     nonce per prepare: a member that fails is excluded and its zone's next
     candidate takes its place (up to four rounds; the last settles for two
     members created);
  5. CAS.

  The loser fences its own prepared segment. The winner installs a writer
  with three ordered lanes.
- **`admit`** (step 0). Before the CAS, the new writer checks three
  things. `E` and its chain must be the predecessor link's fence
  certificate's (`InvalidFence` otherwise). `E` must be bound to the
  predecessor's seal and chain at `E`. `E` must be at least the highest
  verified `signed.commit` read from a quorum of the predecessor's members.
  Otherwise the seal fails with `Corrupted`.
- **Park and end.** A park from Hot requires `Next::Cold.chain` to be the
  recovered chain at `E` (`ChainMismatch{chain}`). `Cold` and `End` record
  `sealed: SealedEnd{genesis, certificate}`; `End.chain` is the recovered
  chain. `adopt` checks a given `sealed` (`InvalidFence`).
- **Append** signs `BatchSeal{last, chain, commit}`, sends the batch on each
  lane, and returns at a quorum of acks with their `witnessed_us`.
  - A `Fenced` refusal breaks the writer as fenced. An `Expired` or
    `NotFound` refusal breaks it as expired. `needs_reseal` then reports
    it. Without a quorum of acks, the append fails with `Fenced`, else
    `Expired`, else `Unavailable`.
  - Beacons carry a fresh seal every `beacon_interval`, which is at most
    (q − d_max)/2.
- **Reads** keep only the prefix that a verified seal covers.
- **`feed`** is the contract's `feed_via`: it walks the segment chain down
  from the head. Below the oldest kept position it answers
  `History{floor}`.
- **`fresh`** shares no query round: each read sends its own after it was
  invoked (T2(i)).
- **`drop_segment`** first runs `drop_admitted` (head, chain walk, root
  `through`, fenced query), then sends `Drop` to every member.
- **Reads of punctured records.** A member that answers `Punctured` is
  skipped; if no member serves the page (and none answered `Trimmed`),
  `read` fails `LogError::Punctured`.
- **Epochs the writer pins** (Q20). Each successful append notes the day of
  its earliest keeper witness; `trim` drops the runs at or below
  `through`. `oldest_epoch_held(segment)` is the oldest run left.
- **Zone loss.** `reseal_paced` runs `reseal` per database through a
  `ResealQueue`: a max-heap on the caller's weight (ties in input order),
  each start admitted by an `Admission` (rate, burst, in flight). `Busy`
  sleeps `retry` and re-enters the heap at its weight.
- **Keeper hints, node side.** `NodeConfig.keeper_hints` makes `connect`
  return a `KeeperDirectory`; `refresh(&log)` lists the zones under
  `keeper/<cell>/` (skipping the reserved `manifest` and `floors`, which
  no keeper zone may be named) and their hints,
  updates the transport's address book (`HintDiscovery`) from live hints
  and installs `keeper_set` of the eligible ones. Members carry no key:
  `Log` checks fence certificates with `CaIdentityVerifier` (the node's
  trust anchors).

## 4. Formats

The current tag of each row replaces the one before it. No old version is
read.

Tombstones keep the live segment's `accepted`, `commit_seen` and
`last_masking` (K4, K7: no reported scalar decreases across a drop). No
format bump: a tombstone is never persisted as such. The WAL's `Dropped`
event still carries only the segment, and replay rebuilds the tombstone
from the live segment its earlier events rebuilt. `commit_seen` is
volatile on restart for live segments and tombstones alike (K7: after a
restart it is at least the max commit over replayed seals; beacon commits
are not persisted).

| Encoding | Where | Tag | Was |
| --- | --- | --- | --- |
| Record digest | `next::log::leaf_digest`, `journal_history::record_digest` | `"logkeeper/record/v1\0"`, then masking u8 (0 or 1), then bytes, under SHA-256 | `SHA-256(bytes)` |
| History proof | `journal_history::proof::InclusionProof::bytes` | `"logkeeper/proof/v11\0"`, position u64, masking u8, record (u32 length, bytes), segment genesis (u32 length, bytes), before 32, seal 112, steps (u32 count; u8 0 and leaf 32 \| u8 1 and a genesis), walk (u32 count of geneses), anchor u8 (0 `Segment`, 1 `Root`), fence (u8 0 \| 1 and a fence certificate of the segment: `p ≤ E(S)` once fenced); a proof of the head's own segment needs `p ≤ seal.commit` or that certificate; every root it anchors on must pass its `RootBasis` check (`Basis`); CONTRACT §8 | `v10` (inherited records anchored on the innermost fetched root, descending checkpoint roots; no fork-boundary crossings in steps), `v9` (no `Flush` basis), `v8` (durable seals under the batch context), `v7` (links without checkpoints, ids over the whole genesis), `v6` (`Fork` bases without a cap), `v5` (`Lost` bases without a genesis or durable root), `v4` (links without `base`), `v3` (fence replies under member fence keys), `v2` (roots without a basis), `v1` (no fence; the head segment's tail verified uncommitted); rev-3 attest wire: deleted |
| Segment genesis | `next::log::SegmentGenesis::bytes`, id tag | `"logkeeper/segment/v16\0"`, `LOG_FORMAT = 12`; the id is the first 16 bytes of `SHA-256(tag ‖ segment_key ‖ SHA-256(bytes))`: the 32-byte `segment_key` after the writer node; each member is keeper u128 and zone (no key); `Predecessor::Root` carries `chain` (32 bytes) then its `RootBasis`; `Predecessor::Segment` is id u128, the old segment's `base` u64, end u64, members, then `chain` (32 bytes), `seal` (u8 0 \| 1, then a batch seal), `fence` (a fence certificate) and `checkpoint` (u8 0 \| 1, then a durable root, the old `segment_key` 32 and the old genesis digest 32) | `v15`, format 11 (no `Flush` basis); `v14`, format 10 (durable seals under the batch context); `v13`, format 9 (links without checkpoints; `SHA-256(tag ‖ bytes)` ids); `v12`, format 8 (`Fork` bases without a cap); `v11`, format 7 (`Lost` bases without a genesis or durable root); `v10`, format 6 (links without `base`); `v9`, format 5 (members end with a 32-byte fence key); `v8`, format 4 (no root basis); `v7`, format 3 (no member keys or certificates); `v6`, format 2 (no root chain) |
| Fence reply | `next::log::SignedFenced` | keeper u128, accepted u64, chain 32, `at_ms` u64, then an identity signature (below) by the keeper's CA-bound key over `"logkeeper/fenced/v1\0" ‖ segment u128 ‖ keeper u128 ‖ accepted u64 ‖ chain 32 ‖ at_ms u64`; checked with `IdentityVerifier` at `at_ms` | Ed25519 under `Member.key` over the same context without `at_ms` (64-byte signature) |
| Fence certificate | `next::log::FenceCertificate::put` | u8 count; each a fence reply as above | each keeper u128, accepted u64, chain 32, signature 64 |
| Root basis | `next::log::RootBasis::put` | u8 0 `Empty` \| 1 `Segment`: segment u128, base u64, members (as in a genesis), end u64, fence certificate \| 2 `Reroot`: a previous root \| 3 `Lost`: the lost segment's genesis (u32 length, `SegmentGenesis::bytes`; its own `Predecessor::Root` basis one level deeper), fence certificate, evidence (u8 count of keepers u128, statement u32 length and bytes), durable root (u8 0 \| 1, then `root_digest` 32, through u64, chain 32, batch seal 112, last_masking u64) \| 5 `Flush`: a `FlushBasis` (the segment's genesis, u32 length and bytes; the durable seal 112; walk, u8 count, each u32 length and genesis bytes; prior, u8 0 \| 1 and a previous root) \| 4 `Fork`: parent db (as in a genesis), `ForkFrom` (u8 0 `Root` and a previous root with no leaves \| u8 1 `Flush`: durable root as in `Lost`, the segment's genesis (u32 length and bytes), walk (u8 count, each u32 length and genesis bytes, at most 16 checked), prior (u8 0 at a checkpoint \| 1 and a previous root)), cap u64. A previous root is `root_digest` 32, through u64, chain 32, its basis (recursively, at most `MAX_REROOT_DEPTH = 256` deep), leaves (u32 count, 32 each) | `Flush` with a required prior (LOG_FORMAT 9); `Fork` without a cap, with leaves to the cut (LOG_FORMAT 8); `Lost` as segment u128, base u64, members, certificate, evidence (no durable root; LOG_FORMAT 7); new (replaces `SealedEnd`) |
| Head record | `next::log::HeadRecord::bytes` | `"logkeeper/head/v12\0"`, format u16 = 12; `Cold` is root, through, chain 32, basis, last masking; `End` is end, root, chain 32, basis, successor, lost, `last_masking` u64; basis is a `RootBasis` | `v11` (no `Flush` basis), `v10` (durable seals under the batch context), `v9` (links without checkpoints), `v8` (`Fork` bases without a cap), `v7` (`Lost` bases without a genesis or durable root), `v6` (geneses with links without `base`), `v5` (fence replies under member fence keys), `v4` (an optional `SealedEnd` instead of a basis), `v3` (no `sealed`), `v2` (no `chain`) |
| Chain digest | `next::log::{chain_base, chain_step}` | base `SHA-256("logkeeper/chain/v1\0" ‖ segment u128)`; step `SHA-256(chain(p−1) ‖ record digest(p))` | new |
| Batch seal | `next::log::BatchSeal` | Ed25519 under `segment_key` over `"logkeeper/batch/v1\0" ‖ segment u128 ‖ last u64 ‖ chain 32 ‖ commit u64`; bytes: last u64, chain 32, commit u64, signature 64 | new |
| Durable seal | `next::log::BatchSeal::durable_message`, `Log::durable_seal`, `DurableRoot.seal` | Ed25519 under `segment_key` over `"logkeeper/durable/v1\0" ‖ segment u128 ‖ last u64 ‖ chain 32 ‖ commit u64`, only at a committed batch end (`last = through`, `commit ≥ through`); bytes as a batch seal. A batch or beacon seal never verifies as one | the batch context |
| Segment wire body | `stream::log::wire` | first byte `0xFE` (flush roots carry a Flush basis; durable seals under their own context; segment links carry an optional `Checkpoint`; a `Fork` basis carries its `cap`; a `Lost` basis its genesis and optional durable root).  `Trim` (9) ends with an optional `TrimSeal` (u8 0 \| 1, then through u64, chain 32, signature 64). `Floor` (11): segment u128, then a `FloorSeal` (through u64, chain 32, u8 tag: 0 writer signature 64; 1 successor signature 64, signed_at_ms u64, identity signature, u8 count of walk geneses each u32 length and `SegmentGenesis::bytes`; 2 node u128, signed_at_ms u64, `RootBasis::put`, identity signature; 3 parked signature 64, `RootBasis::put`). The `Trimmed` event (4) ends with an optional `FloorSeal` (u8 0 \| 1). Segment links carry the old `base`. `SegState` ends with its fence reply: u8 0, or 1 and a fence reply (keeper u128, accepted u64, chain 32, at_ms u64, identity signature). `Append`/`Beacon` carry a seal and `Repair` its seals. `Records` carries the chain below the page and the page's seals. `SegState` carries the `tip` and `signed` seals. `Accepted` (0x82) carries `witnessed_us` i64 after `accepted`. Refusals 14 `Forged`, 15 `Expired`, 16 `Punctured{day u32}`. Events: `Accepted` (2) ends with `day` u32; `Trimmed` (4) ends with the chain at `through` (u8 0 \| 1, then 32 bytes) | `0xFD` (no `Flush` basis), `0xFC` (durable seals under the batch context), `0xFB` (links without checkpoints), `0xFA` (`Fork` bases without a cap), `0xF9` (`Lost` bases without a genesis or durable root), `0xF8` (no `Floor`; `Trimmed` with a `TrimSeal`), `0xF7` (links without `base`), `0xF6` (fence key signatures), `0xF5` (roots without a basis), `0xF4` (no trim seal), `0xF3` (no fence reply), `0xF2` (no `Punctured`, no event day or trim chain) |
| Segment WAL | `stream::log::store` | file magic `LKSEGW13` (flush roots carry a Flush basis; durable seals under their own context; links with checkpoints); every event but `Accepted` as above; `Accepted` only as `SealedAccepted` (tag 6): segment u128, at u64, day u32, count u32, masking u8 × count, seals, `witnessed_us` i64, nonce 12, then the sealed payload (u32 length, ChaCha20-Poly1305 over `u32 len ‖ bytes` per record, tag appended). AAD `"logkeeper/wal/records/v1\0" ‖ segment ‖ at ‖ day ‖ count ‖ masking`. A plain `Accepted` (tag 2) in the WAL is refused | `LKSEGW12` (no `Flush` basis), `LKSEGW11` (durable seals under the batch context), `LKSEGW10` (links without checkpoints), `LKSEGW09` (`Fork` bases without a cap), `LKSEGW08` (`Lost` bases without a genesis or durable root), `LKSEGW07` (`Trimmed` with a `TrimSeal`), `LKSEGW06` (links without `base`), `LKSEGW05` (member fence keys), `LKSEGW04` (roots without a basis), `LKSEGW03` (no trim seals), `LKSEGW02` (records in clear) |
| WAL sealing key | `stream::log::epoch::SealKey` | HKDF-SHA256, salt `"logkeeper/wal/seal/v1"`, IKM the epoch key, info `keeper u128 ‖ cell length u8 ‖ cell ‖ pool ‖ day u32`, output a ChaCha20-Poly1305 key | new |
| Keeper hint | `stream::log::hints::KeeperHint::bytes`, key `keeper/<cell>/<zone>/<hex(SHA-256(keeper))[..2]>/<keeper:032x>` | `"logkeeper/keeper-hint/v4\0"`, keeper u128, zone, address, formats (u16 count, u16 each), state u8 (0 `Serving`, 1 `Draining`), `expires_at_ms` u64, `free` u64, `day` u32, epochs (u16 count, then pool and oldest day u32 each), `born` u32, `since` u32, `incarnation` u64, `forgotten` u32 (0: none); strings are u16 length and UTF-8 | v3 (a 32-byte fence key after the address), v1, v2 |
| Day manifest | `stream::log::hints::DayManifest::bytes`, key `keeper/<cell>/manifest/<day:010>/<keeper:032x>` | `"logkeeper/day-manifest/v2\0"`, keeper u128, day u32, `signed_at_ms` u64, u32 count, then per entry pool (u16 length, UTF-8), segment u128, highest position held of the day u64; then the identity signature over `"logkeeper/manifest/v1\0" ‖ cell (u16 length) ‖ keeper ‖ day ‖ signed_at_ms ‖ entries`. Written once the day is closed, from `since` on; rewritten only smaller | v1 (unsigned) |
| Trim floors | `stream::log::hints::TrimFloors::bytes`, key `keeper/<cell>/floors/<keeper:032x>` | `"logkeeper/trim-floors/v8\0"`, keeper u128, u32 count of floors, each the genesis (u32 length, `SegmentGenesis::bytes`) and the `FloorSeal` (as on the wire; a writer's signature is Ed25519 under the genesis's `segment_key` over `"logkeeper/trim/v1\0" ‖ segment u128 ‖ through u64 ‖ chain`). Rewritten every round from the WAL, compacted | v7 (no `Flush` basis), v6 (durable seals under the batch context), v5 (links without checkpoints), v4 (`Fork` bases without a cap), v3 (`Lost` bases without a genesis or durable root), v2 (writer seals only), v1 (unsigned floors, drops) |
| Retirement | `stream::log::hints::Retirement::bytes`, key `retire/<cell>/<keeper:032x>` (operator role only) | `"logkeeper/keeper-retire/v1\0"`, keeper u128, `through` u32 (`u32::MAX`: all), `at_ms` u64, evidence (u16 length, UTF-8, not empty) | under `keeper/<cell>/retire/` (ignored) |
| Identity signature | `next::log::identity::IdentitySignature::put` (re-exported as `stream::log::identity`) | u8 count of certificates (u32 length, DER each, leaf first), TLS 1.3 scheme u16, signature (u16 length); it signs `context ‖ message` | new |
| Keeper vouch state | `stream::log::store::Vouch`, `<data>/segments/epochs.state` | `"LKEPST01"`, incarnation u64, born u32, since u32, announced u8, closed u32, published u32, CRC32 of the preceding bytes; replaced by write, sync, rename, directory sync | new |
| Local epoch keys (development only) | `stream::log::epoch::LocalEpochKeys` | `<dir>/<cell>/<pool>/<day>`: 32 key bytes, created with `create_new`; a zero-length file is a forgotten epoch; read on every call, so `valid_for` is `L_key` | new |
| Key-home epoch key | `keyhome::KeyHomeEpochKeys` | `keys/<domain>/logkeeper/<cell>/<pool>/epoch/<day>` in both key buckets: `"RKH1"` ‖ revision u64 ‖ the KMS ciphertext of the 32 key bytes, wrapped under the context `"logkeeper/keyhome/epoch/v1/" ‖ "logkeeper/<cell>/<pool>/epoch/<day>"` (`AwsKms` encryption context `{"domain": <domain>, "keyhome-context": <hex>}`); created If-None-Match, the first creator's key wins; forgotten to a tombstone `"RKX1"` ‖ `u64::MAX`, never deleted | `keys/<domain>/logkeeper/<pool>/epoch/<day>` with the cell required to equal the domain (RTDB `626e569479`); keys at the old paths are not read |
| Keeper frame | `stream::kwire` | `u32 length ‖ "LKW1" ‖ body ‖ CRC32`, fragments tagged `0xff`; request tag 19 `Segment{body}`, reply tag 0xac `Segment{body}`; ALPN `logkeeper/kernel/2`. All rev-3 kernel tags are refused | rev-3 kernel tags 1–18, replies 0x80–0xab |
| History export | `conformance::log_history` | JSONL: `{"version":13}`, then one serde `Call{invoked, returned, db, op, outcome}` per line | version 12 (no `Flush` basis), version 11 (durable seals under the batch context), version 10 (`Next::Hot` without `checkpoint`), version 9 (`Fork` bases without a cap), version 8 (`Next::End` without `durable`, `Lost` without genesis), version 7 (links without `base`), version 6 (fence replies with a 64-byte signature, members with keys), version 5 (`sealed` instead of `basis`, `Next::Cold` without `leaves`), version 4 (heads without `chain`/`sealed`) |

## 5. What was kept, and why

- **`Record{bytes, masking}`, the record digest, `last_masking` and
  `masking_base`.** They are r4 features. The digest is the chain's leaf.
- **`ForkBasis`.** It is carried inside RTDB's opaque Cold root (`ForkRoot`)
  and is not interpreted here.
- **`journal-history`** now holds the r4 history proofs only (CONTRACT
  §8). Their anchor is the head register; they walk predecessor links,
  check fence certificates and the writer's batch seal, and keep the
  masking-bound leaf digest. The rev-3 attest library (rosters,
  certificates, Merkle trees and cuts, links, the differential test), the
  rev-3 kernel authority rules and the contract's `Genesis`, `GenesisSpec`,
  `StreamConfig`, `ShareKey`, `Durability`, `Tenure` and `Epoch` are
  deleted: rev 3 never shipped, so no old history needs to verify.
  `Signer` moved into the contract.
- **The archive.** None of it was kept. Cold roots are opaque bytes in the
  head register. History proofs need no archive object. Change feeds read
  write-batch history from RTDB's roots (`Feed::History`).
- **kwire framing.** The frames survive, now carrying a single message
  pair.
- **Verus.** `stream_frame` covers the frame checks. The `history_*` and
  `kernel_authority` areas went with the rev-3 attest library; the link
  floor is the `spike` area's. `log_rules` states the r4 keeper and
  writer laws (K1 to K8, the query combination Q, the writer rule and
  self-seal W) over `log/rules.rs`, the pure rules the keeper's step
  function and the writer decide through; it is **unverified** (written
  without a Verus run, not in CI); K8 is the epoch forget gate
  (`hints::forget_admitted`). Rust tests check every law today (`rules::tests`, the random
  runs of `log/law_tests.rs`). **Open:** a Verus run of `log_rules`, and a
  Verus area for the r4 proof verifier (`history/src/proof.rs`).
- **Lean.** The rev-3 `Attest` model (with `Attest/Exec.lean` and its
  `attest_exec` executable) was deleted: it modelled rosters, `Genesis`,
  links, tenures and Merkle cuts, and nothing in Rust drove it.
  **Open (not started):** the r4 proof-walk model, that a verified proof
  implies the record is in history (the walk, fence certificates, batch
  seals, the chain prefix to a reachable root), with a differential
  driver (`verification/formal-inventory.md`, P1).

## 6. Known gaps

- **Keeper identity renewal needs a restart.** `serve` hands the keeper's
  `NodeIdentity` to its store (fence replies) and its advertiser
  (manifests) once, at start. A renewed certificate is used only after a
  restart, and an expired one signs fence replies that no verifier
  accepts: a failover needing that keeper cannot reach a quorum. Operators
  alert at about 2/3 of the certificate's lifetime and restart. **Later:**
  hot-reload the identity in `Segments` and the `Advertiser` when the
  certificate files change, as `Transport::renew` does for TLS.

- **U18 key retirement is covered by epoch keys** (phase 4). Stored
  records are sealed under daily epoch keys in the key home and their keys
  are forgotten once the day is gone from every live keeper (§2). The
  remaining limits:
  - **Leaks at rest.** Chain digests at batch ends (in seals) and at trim
    floors stay in clear. Together with the previous chain digest they
    confirm a guessed record's bytes, so a low-entropy record is exposed to
    a guess against the WAL until its epoch is forgotten. Record sizes are
    visible.
  - **One lease across two caches.** The key home caches a key for up to
    `L_key` and hands it out with the rest of that lease as `valid_for`;
    the keeper's `EpochCache` keeps it at most `min(L_key, valid_for)`
    after its call. A forgotten epoch's key is therefore usable for at most
    `L_key` after the forget, wherever it is cached. In-memory plaintext
    follows the keeper's lease (`revalidate`).
  - **The forget can wait on an operator.** A keeper that died (or
    restarted empty) before publishing a day's manifest blocks that day's
    forget until `logkeeper retire`; an untrimmed record (a writer that
    broke Q20) blocks it until trimmed. Expired hints block like live
    ones: liveness plays no part in the gate.
  - **Clock skew is liveness only.** A slow keeper's day is pulled past
    the newest forgotten day (hints, `Punctured`); a keeper's manifest of
    a day exists only once it closed the day, so it never holds an
    unlisted record of a forgotten day.
  - **Upgrades.** v1 and v2 hints do not decode, so keepers that
    published only those are not seen by the gate. Phase 4 was never
    deployed; a cell upgrades all keepers at once.
  - **Floors and drops.** Only a signed floor covers (writer, successor,
    node). A record of a segment dropped on some members before any floor
    reached them blocks the forget of its day on every keeper still
    holding it, until that keeper drops it too or takes a floor (a
    tombstone takes none). A floor is compacted against the manifests of
    the publishing keeper's own open days: a manifest of a day it never
    sealed under can lose the floor that covered it (liveness only).
    A successor signs its predecessors once per writer and at most 16
    links deep. Successor and node
    floors trust any in-scope node certificate, as `seal_floor` does:
    a compromised node can attest a floor; a keeper cannot.
  - **Manifest certificates.** A manifest's chain is checked at its
    `signed_at_ms`, so certificate renewal does not void it; there is no
    revocation check.
  - **`LocalEpochKeys`** keeps keys on the keeper's host; it is for
    development only and chosen by name (`local_dev`). Production keepers
    use the key home (`epoch_keys.key_home`).
  - **Key home KMS failover** covers unwraps only: while the primary
    region's KMS is unavailable a keeper reads existing epoch keys through
    the replica, but cannot create a new day's key.
- **`deploy/`** still describes the rev-3 cluster. It describes:
  - the reconciler service and image (`deploy/reconcile`, `reconcile.tf`);
  - the journal and archive buckets;
  - `deploy/init-journal.sh`.

  The verbs those call no longer exist. Only `keeper.sh` writes the r4
  keeper config. The rework needs an operator.
