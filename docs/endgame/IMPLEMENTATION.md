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
| `src/stream/log/epoch.rs` | `EpochKeys` (RTDB's key home implements it), `Key32`, `MemoryEpochKeys`, `LocalEpochKeys`, `EpochCache`, `SealKey` |
| `src/stream/log/admission.rs` | `Admission`: rate and in-flight pacing (L9) |
| `src/stream/log/hints.rs` | `KeeperHint`, `HintStore` (`S3Hints`, `MemoryHints`), `keeper_set`, `epoch_released`, `Advertiser` |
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

  `Tombstone{accepted, chain}` answers `Fenced` with that end, signed
  when it kept the chain there.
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
    chain}` under its fence key (`Segments::with_fence_key`), the chain
    being the keeper's chain digest at `accepted`. A keeper without a fence
    key answers unsigned, and its reply counts toward no certificate.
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
- **Forgetting epochs.** `release_epochs` forgets a day this keeper sealed
  under once it holds no record of it, the day is at least two days old
  (so neither today's key nor the rollover fallback), and the cell-wide
  rule admits it. With `Config.hints`, an `Advertiser` round every
  `ttl/3` publishes the keeper's hint (with its epoch report: its day and
  the oldest day held per pool), lists the cell's hints, and forgets a day
  only when every live hint reports a day at least two past it and holds
  nothing of that pool at or below it (`epoch_released`). Without hints a
  keeper never forgets an epoch.
- **Serving.** The keeper `Config` (JSON) has these fields: `keeper`,
  `listen`, `metrics_listen`, `data`, `zone`, `certificate`, `private_key`,
  `ca`, `sync_mode`, `quiet_ms`, `capacity`, `segment_expiry_secs`,
  `epoch_keys`, `hints{cell, bucket, advertise, ttl_secs}` and `fence_key`
  (a PKCS#8 Ed25519 file, default `<data>/fence.key`, created with a fresh
  key at first start, mode 0600; the public half is printed at start and
  advertised in the hint). `serve` opens `data/segments` and answers
  `Request::Segment` only.
  `serve_with_keys` takes the key home; `serve` uses `epoch_keys`, an
  interim `LocalEpochKeys` directory that must not be under `data` (it
  keeps keys off the data volume but on the host: not L6).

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
  return a `KeeperDirectory`; `refresh(&log)` lists `keeper/<cell>/`,
  updates the transport's address book (`HintDiscovery`) from live hints
  and installs `keeper_set` of the eligible ones. A member's fence key
  comes from its hint's `fence_key`, or from `ConfiguredKeeper.fence_key`.

## 4. Formats

The current tag of each row replaces the one before it. No old version is
read.

| Encoding | Where | Tag | Was |
| --- | --- | --- | --- |
| Record digest | `next::log::leaf_digest`, `journal_history::record_digest` | `"logkeeper/record/v1\0"`, then masking u8 (0 or 1), then bytes, under SHA-256 | `SHA-256(bytes)` |
| History proof | `journal_history::proof::InclusionProof::bytes` | `"logkeeper/proof/v1\0"`, position u64, masking u8, record (u32 length, bytes), segment genesis (u32 length, bytes), before 32, seal 112, steps (u32 count; u8 0 and leaf 32 \| u8 1 and a genesis), walk (u32 count of geneses), anchor u8 (0 `Segment`, 1 `Root`); CONTRACT §8 | rev-3 attest wire (`logkeeper/leaf/v2`, Merkle inclusion, cuts, certificates, roster anchors): deleted |
| Segment genesis | `next::log::SegmentGenesis::bytes`, id tag | `"logkeeper/segment/v8\0"`, `LOG_FORMAT = 4`: the 32-byte `segment_key` after the writer node; each member ends with its 32-byte fence key; `Predecessor::Root` carries `chain` (32 bytes); `Predecessor::Segment` carries `chain` (32 bytes), `seal` (u8 0 \| 1, then a batch seal) and `fence` (a fence certificate) | `v7`, format 3 (no member keys or certificates); `v6`, format 2 (no root chain) |
| Fence reply | `next::log::SignedFenced` | Ed25519 under the member's fence key over `"logkeeper/fenced/v1\0" ‖ segment u128 ‖ keeper u128 ‖ accepted u64 ‖ chain 32` | new |
| Fence certificate | `next::log::FenceCertificate::put` | u8 count; each keeper u128, accepted u64, chain 32, signature 64 | new |
| Head record | `next::log::HeadRecord::bytes` | `"logkeeper/head/v4\0"`, format u16 = 4; `Cold` is root, through, chain 32, sealed, last masking; `End` is end, root, chain 32, sealed, successor, lost, `last_masking` u64; sealed is u8 0, or 1, the genesis (u32 length, bytes) and a fence certificate | `v3` (no `sealed`), `v2` (no `chain`) |
| Chain digest | `next::log::{chain_base, chain_step}` | base `SHA-256("logkeeper/chain/v1\0" ‖ segment u128)`; step `SHA-256(chain(p−1) ‖ record digest(p))` | new |
| Batch seal | `next::log::BatchSeal` | Ed25519 under `segment_key` over `"logkeeper/batch/v1\0" ‖ segment u128 ‖ last u64 ‖ chain 32 ‖ commit u64`; bytes: last u64, chain 32, commit u64, signature 64 | new |
| Segment wire body | `stream::log::wire` | first byte `0xF4`. `SegState` ends with its fence reply: u8 0, or 1, keeper u128, accepted u64, chain 32, signature 64. `Append`/`Beacon` carry a seal and `Repair` its seals. `Records` carries the chain below the page and the page's seals. `SegState` carries the `tip` and `signed` seals. `Accepted` (0x82) carries `witnessed_us` i64 after `accepted`. Refusals 14 `Forged`, 15 `Expired`, 16 `Punctured{day u32}`. Events: `Accepted` (2) ends with `day` u32; `Trimmed` (4) ends with the chain at `through` (u8 0 \| 1, then 32 bytes) | `0xF3` (no fence reply), `0xF2` (no `Punctured`, no event day or trim chain) |
| Segment WAL | `stream::log::store` | file magic `LKSEGW03`; every event but `Accepted` as above; `Accepted` only as `SealedAccepted` (tag 6): segment u128, at u64, day u32, count u32, masking u8 × count, seals, `witnessed_us` i64, nonce 12, then the sealed payload (u32 length, ChaCha20-Poly1305 over `u32 len ‖ bytes` per record, tag appended). AAD `"logkeeper/wal/records/v1\0" ‖ segment ‖ at ‖ day ‖ count ‖ masking`. A plain `Accepted` (tag 2) in the WAL is refused | `LKSEGW02` (records in clear) |
| WAL sealing key | `stream::log::epoch::SealKey` | HKDF-SHA256, salt `"logkeeper/wal/seal/v1"`, IKM the epoch key, info `keeper u128 ‖ cell length u8 ‖ cell ‖ pool ‖ day u32`, output a ChaCha20-Poly1305 key | new |
| Keeper hint | `stream::log::hints::KeeperHint::bytes`, key `keeper/<cell>/<zone>/<hex(SHA-256(keeper))[..2]>/<keeper:032x>` | `"logkeeper/keeper-hint/v2\0"`, keeper u128, zone, address, fence key 32, formats (u16 count, u16 each), state u8 (0 `Serving`, 1 `Draining`), `expires_at_ms` u64, `free` u64, `day` u32, epochs (u16 count, then pool and oldest day u32 each); strings are u16 length and UTF-8 | `v1` (no fence key) |
| Local epoch keys (interim) | `stream::log::epoch::LocalEpochKeys` | `<dir>/<cell>/<pool>/<day>`: 32 key bytes, created with `create_new`; a zero-length file is a forgotten epoch; read on every call, so `valid_for` is `L_key` | new |
| Keeper frame | `stream::kwire` | `u32 length ‖ "LKW1" ‖ body ‖ CRC32`, fragments tagged `0xff`; request tag 19 `Segment{body}`, reply tag 0xac `Segment{body}`; ALPN `logkeeper/kernel/2`. All rev-3 kernel tags are refused | rev-3 kernel tags 1–18, replies 0x80–0xab |
| History export | `conformance::log_history` | JSONL: `{"version":5}`, then one serde `Call{invoked, returned, db, op, outcome}` per line | version 4 (heads without `chain`/`sealed`) |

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
  floor is the `spike` area's. **Open:** the r4 keeper (`log/keeper.rs`)
  and the r4 proof verifier (`history/src/proof.rs`) have no Verus area.
  Rust tests cover append, fence, fence certificates, repair, masking,
  expiry and proofs.
- **Lean.** `verification/lean/Logkeeper/Attest` (with its `attest_exec`
  executable and `Attest/Exec.lean`, the JSONL reference verifier of the
  deleted W4 differential gate) models the rev-3 attest proofs: rosters,
  `Genesis`, links, tenures and Merkle cuts. Nothing in Rust drives it now.
  **Open:** it should be replaced by a model of the r4 proof (the walk,
  fence certificates, batch seals, the chain prefix to a reachable root)
  and a new differential driver, or deleted.

## 6. Known gaps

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
  - **Expired hints do not block forgetting.** A keeper partitioned past
    its hint's expiry may still hold that day's records; they are lost if
    their writer did not flush within the epoch (Q20).
  - **Clock skew.** Each keeper labels records with its own day; skew
    beyond a day can make a keeper seal under an epoch others consider
    released. The two-day margin of `epoch_released` absorbs skew below a
    day.
  - **`LocalEpochKeys`** keeps keys on the keeper's host. Production
    keepers run `serve_with_keys` with RTDB's `KeyHomeEpochKeys` (once it
    implements the trait).
- **`deploy/`** still describes the rev-3 cluster. It describes:
  - the reconciler service and image (`deploy/reconcile`, `reconcile.tf`);
  - the journal and archive buckets;
  - `deploy/init-journal.sh`.

  The verbs those call no longer exist. Only `keeper.sh` writes the r4
  keeper config. The rework needs an operator.
