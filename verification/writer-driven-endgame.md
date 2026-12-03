# The writer-driven journal: endgame

> **Superseded** by [`docs/endgame/SPEC.md`](../docs/endgame/SPEC.md) (revision 3) and the
> endgame hard cutover. Writer-driven reconfiguration (`Reconfigure`, `StartMove`), `Guard`
> and the repairer are deleted, and so are the Lean models and gates this file cites
> (2026-12-04; see [`formal-inventory.md`](formal-inventory.md)). Kept as the design record.

2026-11-29. This is the design spec for the owner-approved endgame:
- chained authority;
- writer-driven reconfiguration;
- batch append;
- the items raised by the RTDB spec (RTDB `writer-driven-spec`,
  `dev/doc/rtdb-multi-writer-driven.md`, requirements A1–A8 and H1–H9) and by the
  deletion audit.

It amended the earlier target journal and superseded the notes on automatic repair and
authenticated history. Implementation agents followed it. [`target-journal.md`](target-journal.md)
now describes the system as built, with these notes folded in; this file stays as the design
record: the reasoning, the implementation waves (section 16) and the deletion order (section
15). Section 17 lists the owner decisions.

Base: `writer-driven/land` (`2dff94d9`), which merges `main` and contains
`writer-driven/authenticated` and `af9a1dc4` ("report an append as Fenced only when no
keeper may hold it"). It had not reached `origin/main` (`f22c68c1`) when this was
written.

Amended 2026-11-29 with the coordinator's decisions on section 17:
- content-addressed stream IDs, with no registry (D1, D2);
- a 5 s `lane_timeout` and a 60 s `idle_after` (D5);
- record-then-create with an idempotent `create(genesis)`, so there is no orphan sweeper (D13);
- the remaining decisions accepted as written.

**Hard cutover.** Logkeeper was never deployed in production. Nothing here carries
backward compatibility, a migration path or a format version. Record formats, wire
messages, the WAL, checkpoints, the ledger and archives all change in place. The
consensus keeper, the `ordered` journal and the classic client and server are deleted
outright (section 15). File magics are type tags only, with no version digit.

---

## 1. Decisions in one page

1. **Authority is a chain of signed links, outside the LSN space.**
   - Every stream has a **chain**. Its links are `Genesis`, `Seal` (writer epochs),
     `Reconfigure` (ensemble and key changes) and `Delete` (tombstone).
   - A link is an **entry** in the keeper log, beside batches of records, but it takes
     no LSN. `append(at)`, `head`, `read` and `trim` count consumer records only (A1).
   - Links are accepted, ranked, recovered and committed by the protocol that already
     commits records, so they need no second consensus.
2. **One trust anchor per journal.** The anchor is the genesis of the journal's own
   chain: the `JournalId` plus the first journal ensemble's keys.
   - The **journal chain** records the journal ensemble, keeper enrollments, key
     rotations and retirements.
   - **Stream IDs are content-addressed.** `create` returns
     `StreamId = H(genesis)`, where the genesis binds the `JournalId`, the creator's
     writer identity, a fresh random nonce and the first ensemble. Uniqueness comes from
     collision resistance, with no second consensus protocol.
   - Verification walks: anchor → journal chain (for the genesis keys) → genesis
     (checked against the ID) → stream chain. A verifier needs no key list.
3. **Keepers sign only committed state, and the signature rides on the
   acknowledgement.**
   - Each keeper signs one Merkle root per WAL round. It covers every committed head,
     link and admission that changed in that round.
   - The reply to each request carries that keeper's share for its stream.
   - A majority of identical shares is a **certificate**. Tree heads and links are both
     certified this way.
   - The writer piggybacks the newest certified head on its next request, and every
     keeper durably keeps the newest one it has seen.
   - So signed heads cost no extra round, and a lone survivor of a quorum loss holds a
     certified head covering everything up to about the last commit (A8). There is no
     `Sign` or `Certify` request.
4. **Reconfiguration is a link a live writer appends.**
   - The writer adds a learner lane for the spare and catches it up while appends
     continue.
   - When the spare holds every assigned entry, the writer appends a `Reconfigure`
     link. That link embeds the spare's admission, which attests that it holds the full
     history.
   - There is no fence, no new epoch and no seeding step. Admission waits about one
     round trip at the barrier.
   - The repair daemon seals only idle streams, then calls the same writer code.
5. **Batch append is `append` with a slice.**
   - `append(stream, epoch, at, records: Vec<Bytes>)` keeps the seven verbs.
   - A batch commits as a contiguous prefix, as RTDB requires (A3).
   - Each record gets its own LSN and its own leaf.
   - Signatures are per keeper WAL round, never per record.
6. **Authentication is unconditional.** Every keeper has a history key, every stream
   keeps leaves, and every stream is chained.
7. **Immutability is structural.**
   - A `StreamId` is the digest of its genesis, so it cannot name two histories.
   - A `Delete` link is terminal.
   - Positions sit in an append-only Merkle tree whose certified heads are consistent by
     the no-fork theorem (section 4.8).
8. **A stream that loses a majority is lost.**
   - Logkeeper never recovers from a minority.
   - A survivor serves verifiable **salvage**: its stored certified head, its records
     and leaves through that head, and the chain.
   - RTDB restores into a successor stream.

**Trust model.**
- Keepers follow the protocol (crash-fault). Writers and the repairer are
  authenticated, authorized clients that follow the protocol. These assumptions are
  the same as in `target-journal.md`.
- An attacker may steal private keys, but steals fewer than a majority of the keys
  of any ensemble that governs a link or a head. That bound includes keys
  taken after the keeper has left that ensemble.
- A keeper zeroes a private key once no chain on it names that key (section 4.10).
- Signatures therefore make every proof unforgeable by anyone holding fewer keys,
  including an attacker who tampers with archives, transport or storage.
- Full BFT against a keeper that lies in the protocol is out of scope, as it is for
  the consensus keeper's authenticated history.

---

## 2. Terms

| Term | Meaning |
| --- | --- |
| record | One opaque consumer payload at one LSN. |
| batch | The records of one `append` call. |
| entry | The keeper log's unit of acceptance: a run of records, a timed record, or a link. |
| LSN | A record position. Links take none. |
| tail, head, floor | The last accepted LSN, the last committed LSN, and the first retained LSN (`target-journal.md`). |
| chain, link | A stream's authority sequence. Links are indexed from 0 (genesis). |
| chain tail, chain head | The index of the last accepted link and of the last committed link. |
| ensemble | The three members governing the entries after a link. |
| member | `{ keeper, key, attestation }` for one stream. |
| journal stream | The stream whose genesis is the anchor. It holds the journal chain. Its ensemble is the **journal ensemble**. |
| roster | The enrolled keepers at a journal-chain link, with keys and zones. |
| spare, learner | A roster keeper outside a stream's ensemble; a keeper holding a copy without being a member. |
| share | One keeper's round signature plus the Merkle path of one statement in that round. |
| certificate | Shares over one identical statement from a majority of the right ensemble. |
| certified head | A tree head with a certificate. RTDB calls the opaque wrapper `AuthenticatedCut`. |
| admission | A joining keeper's signed statement that it holds the full history. |
| anchor | The journal genesis, given to consumers as one opaque file. |
| checkpoint | A verifier's pinned chain state, which lets it start mid-chain. |

---

## 3. Entries: links take no LSN (A1)

### 3.1 The keeper log

```
Entry = Records(Vec<Bytes>)            // n ≥ 1 records, LSNs at .. at+n-1
      | Timed { evidence, payload }    // one record
      | Link(Link)                     // no LSN; chain index = previous + 1
```

Each link records `at`, the LSN of the last record before it. Several links may share an
`at`. A keeper's accepted state is `(tail, chain_tail)` and its committed state is
`(head, chain_head)`.

Within one epoch, all entries come from one proposer in one order, and every keeper holds
a prefix of that order. So the pairs compare lexicographically in the same order as
prefix inclusion.

- **Ranking at seal:** the highest `(synced, tail, chain_tail)` wins. This replaces
  `(synced, tail)`.
- **Publication** carries `head` and `chain_head` together, as one cut of the entry
  sequence. A keeper refuses a publication in which a link with `at < head` lies above
  `chain_head`, or in which the link at `chain_head` has `at > head`.
- **Epoch runs disappear.**
  - Records after `Seal(e).at`, up to the next `Seal.at`, are epoch `e`'s.
  - Adopted records keep their own epoch and all lie at or below the adopting
    `Seal.at` (section 4.3).
  - `EpochRun` and the `runs` fields are deleted.
- **Trim** discards records only. Links and leaves are never trimmed.

### 3.2 Consumer arithmetic is unchanged

| Call | Rule |
| --- | --- |
| `append` | Takes `at`. Requires `at == head + 1`, where `head` counts records only. |
| `head` and `seal` | Return record LSNs. |
| `read` | Returns records only. A `Page` has no typed entries. |
| `trim` | Takes a record LSN. |

RTDB's `checkpoint.through == floor - 1`, its "the head record is the state" rule and
its timed originals at `companion + 1` hold unchanged.

If links occupied LSNs, a writer could not insert a `Reconfigure` without shifting the
consumer's pipelined `append(at)` calls.

---

## 4. Chained authority

### 4.1 The journal chain and the anchor

The journal stream is an ordinary stream whose ID is the digest of the journal genesis.
It carries links only, and no consumer records.

- **Genesis.** `JournalGenesis = "logkeeper/journal\0" ‖ journal: u128 ‖ Ensemble`, where
  each member also carries its `zone`. The **anchor** file holds these bytes. RTDB loads
  the file without parsing it.
  - `journal()` returns the `JournalId`.
  - `independent_of(other)` requires distinct journal IDs and disjoint genesis keeper
    IDs, history keys, and attestation keys (A6). Physical fault domains and later
    roster changes require separate checks.
- **Links.** `Seal` (the operator's or repairer's tenure) and `Reconfigure` (changes the
  journal ensemble), plus two journal-only kinds:
  - `Enroll { member, zone }`: adds a keeper, or rotates its key or attestation key;
  - `Retire { keeper }`: removes a keeper from the roster.
- **Roster at journal link `k`.** The genesis members, plus enrollments, minus
  retirements, through `k`. Writers place streams and choose spares from the roster.
  Writers and verifiers take keys and zones from it. This replaces `Describe` and the
  zones in repairer config.
- **Writing it.** Operator commands run through the ordinary `Writer`
  (`logkeeper journal enroll | retire`, section 12.2). The repairer runs `Reconfigure` of
  the journal ensemble when one of its members is lost (section 5.6).

### 4.2 Content-addressed stream IDs

`StreamId = u128(SHA-256(Genesis)[0..16])` (section 4.3). The genesis binds:
- the anchor's `JournalId`;
- the creator's authenticated writer identity;
- a fresh 128-bit random nonce;
- the roster link its keys come from;
- the first ensemble, with keys.

**Record, then create.** The ID is a pure function of the genesis, so the consumer knows
it before any I/O:
1. Build the genesis with a fresh nonce.
   - `Writer::genesis()` fills in the journal, the writer identity, the nonce, the
     roster link and the placement from its verified roster.
   - The pure `journal_history::genesis(..)` builds the same bytes from explicit inputs.
2. Record the genesis durably on the consumer side. Its ID is
   `journal_history::stream_id(&genesis)`.
3. Call `create(genesis)`. It is idempotent: an identical genesis returns the same
   stream.

A crash at any point therefore leaves either nothing or a recorded genesis, which the
consumer re-creates on restart. No orphan stream can exist, so nothing has to reclaim
one.

**Keeper side.**
- The writer sends `Create { genesis }` to the three genesis members.
- Each member checks that the genesis names it with a key it holds, derives the ID
  itself, and persists chain `[genesis]`.
- The call returns once two members hold the genesis, which takes one round trip.
- A member that is down does not block creation. Keys come from the roster, so the
  stream starts degraded and its first writer reconfigures it (section 5).
- While fewer than two named members can accept, `create` returns `Unavailable`. A
  consumer that gives up on a recorded genesis records a fresh one instead. The
  abandoned ID never existed.

**What the ID gives.**
- **Uniqueness.** Two distinct geneses have distinct IDs, unless SHA-256 collides.
- **Never recreated.** Re-creating a deleted ID would need the identical genesis bytes.
  Those bytes are the deleted stream's own genesis, whose members hold its chain through
  `Delete` and refuse. Any second history under that genesis would also contradict the
  no-fork theorem.
- **Self-certifying.** The genesis carries no signature. A verifier hashes it, compares
  it with the ID, and checks its keys against the roster. A forged genesis only produces
  a new ID that nobody references.

**Placement.** The writer takes one roster keeper per zone, by a rendezvous hash of the
nonce. Placement has no role in safety.

**Creation races.** Only the consumer can name what a stream is for. RTDB appends each
database-to-genesis mapping to its own fenced control stream *before* calling `create`,
so the control stream's single writer resolves creation races. The control stream's own
genesis and ID live in the RTDB binding, next to the anchor.

### 4.3 Stream formats

**Keyed opening evidence.**
`StreamKey` addresses an exact key within a journal and a commissioned namespace.
Its stream ID is the first 128 bits of `SHA-256("logkeeper/stream-key/v1\0" ‖ journal ‖ namespace ‖ key)`, independent of the chosen placement.
`OpeningClaim` binds that address to the full initial placement descriptor and verifies its exact signed inclusion under the namespace's stream and the journal anchor.
Keepers must enforce a single opening decision for each key before issuing its proof.
A commissioned opening namespace uses a tagged stream whose records form an immutable point index of placement claims.
Keepers validate the new key and its changed index path when accepting a claim or copying the namespace to an incoming member.
A namespace retains its claim records for the lifetime of the journal.
`Writer::open_keyed` looks up or conditionally records the first placement in that namespace, then creates the directly addressed stream with the signed receipt.
Each writer serializes its local opening decisions and reuses an active namespace seal until it is fenced or needs recovery.
The keyed genesis binds the selected placement in its chain digest and carries the opening proof as separate evidence.
Reconfiguration transfers the namespace's exact retained prefix and preserves the stable addresses and signed history of all its streams.

**Splitting opening ranges.**
The logical namespace and its key addresses stay fixed when the opening authority delegates an exact hash prefix.
The source seals its governing stream, recovers its accepted tail, and conditionally appends a freeze for that prefix at the observed head.
The freeze commits the last claim root for the prefix, its generation and one exact incoming authority.
Keepers apply the freeze to all later append and sync acceptance for the prefix.
The receiver stages the authenticated subtree and verifies that it contains every selected address under the frozen root, including the selections of deleted streams.
It appends adoption under its own seal only after verifying the source's certified freeze and the complete imported root.
Only the designated receiver may open previously absent keys after adoption.
A crash or lost reply reopens the two committed authority states and retries the same transfer.
The signed opening proof for a new key carries the exact range delegation and the receiver's placement claim under the original journal anchor.

[`RangeTransfer.tla`](opening-range/RangeTransfer.tla) models the freeze and adoption as ordered durable decisions and treats replies and transfer staging as recoverable state.
The runtime currently moves complete namespace ownership using stream reconfiguration.
Range splitting requires the freeze and adoption records in native namespace acceptance, authenticated subtree export and import, and delegation-aware opening proof verification.

All integers are big-endian, all hashes are SHA-256 and all signatures are Ed25519. Each
domain string ends in a NUL byte.

```
Member     = keeper: u128 ‖ key: [32] ‖ attestation_flag: u8 ‖ attestation: [32] if flag = 1
Ensemble   = Member × 3, distinct nonzero keepers, distinct keys

Genesis    = "logkeeper/genesis\0" ‖ journal: u128 ‖ creator_len: u16 ‖ creator identity
             ‖ nonce: u128 ‖ roster_link: u64 ‖ Ensemble
digest(0)  = SHA-256(Genesis)                         // members and keys must equal roster(roster_link)
StreamId   = u128 from digest(0)[0..16]

Link n ≥ 1 = "logkeeper/link\0" ‖ stream: u128 ‖ index: u64 ‖ previous: [32]
             ‖ epoch: u64 ‖ at: u64 ‖ kind: u8 ‖ body
digest(n)  = SHA-256(Link n)
  1 Seal         body = proposal: u128 ‖ identity_len: u16 ‖ identity
  2 Reconfigure  body = slot: u8 ‖ Member ‖ admission: Share
  3 Delete       body = (empty)
  4 Enroll       body = Member ‖ zone_len: u8 ‖ zone          (journal stream only)
  5 Retire       body = keeper: u128                          (journal stream only)
```

The fields cover these facts:
- **Genesis** binds the journal, the creator, a nonce, the roster link its keys come
  from, and the first ensemble. Its digest is the stream ID.
- **Seal** binds the epoch to the writer's authenticated identity and proposal ID. Its
  `at` is the adopted tail, so later records are that epoch's.
- **Reconfigure** binds one slot change and the joiner's admission. A key rotation is a
  `Reconfigure` that keeps the keeper and changes its key.
- **Delete** is terminal. Its `at` is the final size.

`Leaf` is unchanged: `{ stream, at, writer_epoch, payload_sha256, timing }`, domain
`logkeeper/leaf\0`.

### 4.4 Signatures: one per keeper WAL round, delivered with the acknowledgement

A keeper signs only **committed** facts. Each one is a **statement**:

| Statement | Bytes | When it enters a round |
| --- | --- | --- |
| Head | `"logkeeper/head\0" ‖ stream ‖ size ‖ root ‖ link ‖ digest(link)` | The keeper's committed `(head, chain_head)` changed in this round. `root` is over its leaves `1..=head`. |
| Link | `"logkeeper/link-commit\0" ‖ digest(n)` | Link `n` committed in this round, and this keeper is in the ensemble before `n`. |
| Admission | `"logkeeper/admission\0" ‖ previous ‖ Member` | This learner has completed catch-up (section 5.3). |
| Timed sample | `stream::timed` statements | Unchanged, but signed with the member's `attestation` key, not in the round. |

At the end of each WAL round:
1. The keeper builds an RFC 6962 tree over the round's statements, ordered by stream and
   then by kind.
2. It signs `"logkeeper/round\0" ‖ keeper ‖ round_size ‖ round_root` once with its history
   key.
3. Every reply carries the shares for that request's stream: the round signature, the
   statement's index, and its path. Each share travels with its statement, as a one-share
   `Certificate`, so the writer merges identical statements from different keepers
   without recomputing a root.

```rust
pub struct Share { pub keeper: KeeperId, pub round_size: u32, pub index: u32, pub path: Vec<Digest>, pub signature: [u8; 64] }
pub struct Certificate { pub statement: Statement, pub shares: Vec<Share> }   // ≥ 2 distinct signers
```

**Certificates.**
- **Tree head** under link `k`: shares over one identical head statement from two
  members of `ensemble(k)`.
- **Link** `n`: two members of the ensemble before `n`.

Publication sends the same `head` to every lane in the same request, so the replies'
head statements match in the common case.

**Piggyback.**
- When the writer holds a certificate for a head newer than the last one it sent, it
  attaches it to the next `Append`, `Seal` or `Sync`, together with any new link
  certificates. It does this at most once per `certify_interval` per keeper (default
  10 ms; section 17, D6). A lane that stays idle for `certify_interval` sends one
  trailing empty `Append` carrying it.
- Keepers store the newest certified head per stream, and every link certificate, in the
  stream view. Both reach the WAL inside the request that carried them. A keeper also
  keeps its own share of each link it commits (section 5.5).
- Keepers do not verify piggybacked certificates, because the writer is trusted.
  Verifiers check them.
- No reply is delayed for a signature beyond the round's single signing, and no request
  exists only to obtain signatures.

**Cost.**

| Party | Cost |
| --- | --- |
| Keeper | One Ed25519 signature per WAL round, about 20 µs, for all streams in the round. One SHA-256 per changed statement. An inclusion path per reply: 32 bytes × ⌈log₂ statements in the round⌉, about 320 bytes for 1,000 streams in a round. |
| Writer | No signature verification on the append path. One certificate per stream per `certify_interval` on the wire, about 1 KB. |
| Verifier | Per certificate: two signature checks and two paths. |

Nothing is per record, per batch or per request.

**Why sign the committed head, not the accepted tail.** The suggested design signs each
keeper's acceptance over `(stream, size, root, ensemble)`. That is worse, for two
reasons:
1. **Weaker under key theft.** An acceptance proves only that one keeper accepted. A
   majority of acceptances at one epoch does prove a commit, but then a certificate made
   of one honest acceptance plus one stolen key would certify a prefix that never
   committed. Such shares exist: the writer receives them for suffixes that a later
   epoch supersedes. Signing committed state keeps the property that any single genuine
   signature attests a commit.
2. **More work.** Signing the tail forces keepers to keep Merkle roots over uncommitted
   suffixes and roll them back when a `Sync` replaces them. Signing the head uses only
   committed leaves.

Head signing costs one round of lag: a reply certifies the head the keeper knew when the
request arrived, which is the previous commit. That is exactly "covering everything up
to the previous commit", which is what A8 asks for.

### 4.5 Keeper rules for links and signatures

These rules are added to section 7.

1. **Accept.** A link entry in `Append` or `Sync` is accepted only if all of these hold:
   - `index = chain_tail + 1` and `previous = digest(chain_tail)`;
   - `at` equals the tail at that point;
   - no `Delete` precedes it.

   In addition, by kind:
   - In `Append`, `epoch` equals the promise. A `Seal` link must match the promised
     epoch, identity and proposal exactly.
   - A `Reconfigure` changes exactly one slot, and its admission share verifies under the
     incoming key.
   - Journal-only kinds appear only in the journal stream.
   - `Sync` installs adopted links of older epochs after checking their linkage.
2. **Sign only committed facts.** Signing follows section 4.4. A keeper signs a head
   statement only for its committed `(head, chain_head)`, and only as a member of the
   ensemble at `chain_head`. It never signs any other size or link.
3. **One committed link per index.** A committed link is never replaced. An uncommitted
   link can be superseded by a higher-epoch `Sync`, exactly like an uncommitted record.

### 4.6 Verification algorithm

```
verify(anchor, stream, proof) where proof = { journal_links, genesis, stream_links, certified_head? }

1. Journal chain:
   state_J = from anchor (JournalGenesis)
   for each journal link: verify_link(state_J, link)        // as below; Enroll/Retire update the roster
2. Genesis:
   require u128(SHA-256(genesis)[0..16]) = stream
   require genesis.journal = anchor.journal
   require genesis.Ensemble = roster(genesis.roster_link), with the same keys
3. Stream chain:
   state = { index 0, digest(genesis), genesis.Ensemble, epoch 0, at 0, deleted false }
   for each link n: verify_link(state, n)
4. Certified head under link k:
   require head.link = k, digest(k) = head.digest, ≥ 2 distinct shares from ensemble(k)
   require head.size ≥ at(k)                  // the publication rule: link k's at ≤ head
   if k < tip: require head.size ≤ at(k+1)
   if link k is a Delete: require head.size = at(k)
   require (size = 0) ⇔ (root = empty root)

verify_link(state, n):
  require !state.deleted, n.index = state.index + 1, n.previous = state.digest, n.at ≥ state.at
  require Link certificate: ≥ 2 distinct shares from state.ensemble over LinkCommit(digest(n))
  Seal:        require n.epoch > state.epoch; state.epoch = n.epoch
  Reconfigure: require n.epoch = state.epoch; one slot replaced; incoming keeper and key unused
               by the other two; admission share verifies under the incoming key over
               Admission(state.digest, member)
  Delete:      require n.epoch = state.epoch; state.deleted = true
  Enroll/Retire (journal only): require n.epoch = state.epoch; update the roster
  state.index, state.digest, state.at = n.index, digest(n), n.at

share check: recompute round_root from statement + index + path; Ed25519 verify over
             "logkeeper/round\0" ‖ keeper ‖ round_size ‖ round_root with the member's key
```

**Cost.** Each share costs one signature check and one path.

| Item | Cost |
| --- | --- |
| A link | At most 3 shares: 2 for the certificate, plus 1 for a joiner's admission. |
| A head | 2 shares. |
| A stream with `L` links | `≤ 3L + 2` signature checks, plus one hash for the genesis. |

`L` counts seals, reconfigurations and rotations, not records. At 50 µs per check, 1,000
takeovers verify in about 150 ms. A verifier caches its state as a checkpoint
(section 4.9), so later verifications pay only for new links.

The journal chain is short (fleet events only) and is cached per anchor.

Proof costs:
- **Inclusion:** `⌈log₂ size⌉` hashes.
- **Consistency:** `O(log size)` hashes.

### 4.7 Cuts, proofs and archives

Every proof carries its `Authority`: the journal links through the genesis's roster
link, the genesis, and the stream links through the head's link. It can also start from
a checkpoint the verifier names.

| Proof (RTDB name) | Contents | Verification |
| --- | --- | --- |
| `Cut` (`AuthenticatedCut`) | `head: certified head (size ≥ end)`, `end`, `root_at_end`, `consistency path end → head.size`, `authority` | authority, then the certified head, then the RFC 6962 consistency proof that `root_at_end` is the prefix root at `end`. `end = head.size` needs no path. |
| `Inclusion` (`HistoryInclusion`) | `leaf, path, cut` | cut, then the leaf path at `cut.end`. Also, `leaf.writer_epoch` must equal the epoch of the last `Seal` with `at < leaf.at`. |
| `Consistency` | `earlier: Cut, later: Cut, path` | Both cuts verify under one authority, then the path. Cuts may name different links, so a proof crosses reconfigurations with no extra rule. |
| `Archive` (`HistoryArchive`) | `cut, leaves 1..=end` | cut, then the root over the leaves. **Plus one writer at a time:** each leaf's epoch equals the epoch of the `Seal` interval that contains it. |

- A cut at any size at or below a certified head needs no new signature. So
  `cut(stream, size)` waits only until some certified head covers `size`. On an active
  stream that takes at most `certify_interval`. On an idle stream the trailing
  piggyback has already done it.
- Archive file: magic `LKARCHIV`, then the authority, the cut and the leaves, framed by
  `history/archive.rs`.
- `Archive::recertify` is deleted. Old heads stay valid after rotation, because their
  signers' keys remain in the chain.

### 4.8 No-fork theorem

**Theorem.** Suppose two cuts of stream `S` verify under anchor `A`. Then their prefixes
are consistent, and the authorities they carry agree on every link they share.

**Lemma 1 (one committed entry sequence per stream).** The keeper protocol refines
`PrefixAgreement` over entries. Records and links are entries ranked by the one key
`(synced, tail, chain_tail)`.
- A commit needs acceptance by a majority of the governing ensemble, and then
  publication. A `Reconfigure` link needs a majority of the ensemble it names as well
  (section 5.3).
- Any later election reaches a majority, which intersects the committing one, and adopts
  the highest-ranked history.

So at most one entry is committed at each point of the sequence, and at most one link at
each chain index. This applies to the journal stream too.

**Lemma 2 (certificates attest to commits).** A certificate needs two distinct signers
from the right ensemble, and fewer than a majority of those keys are stolen. So at least
one share is genuine. A keeper signs only committed facts (rule 4.5.2). Each kind
follows:
- **Link:** a genuine link share means the link committed. By Lemma 1 it is the unique
  committed link at its index.
- **Head:** a genuine head share means the signer's committed prefix has that size and
  root.

**Lemma 3 (one authority).**
- Both proofs present a genesis whose digest truncates to `S`. Two different geneses
  would be a SHA-256 collision on 128 bits (section 17, D1), so both proofs start from
  the same genesis.
- Its keys are checked against the roster of a journal chain that is unique from the
  shared anchor (Lemmas 1 and 2).
- By induction over link certificates (Lemma 2), the two proofs agree on every stream
  link they share.

**Lemma 4 (one ensemble, quorum intersection).** Take two certified heads under the same
link `k`. Each contains a genuine share from `ensemble(k)`. Both genuine shares describe
committed prefixes of the single committed record sequence (Lemma 1). So equal sizes have
equal roots, and different sizes are prefixes of one another. Intersection is used
inside Lemma 1, where any two majorities of one ensemble share a member.

**Lemma 5 (hand-off across a change).** Take heads under links `k` and `k' > k`.
- A keeper signs only its committed `(head, chain_head)`. The publication rule
  (section 3.1) makes `head > at(k+1)` imply `chain_head ≥ k+1`. So a genuine head
  under `k` has `size ≤ at(k+1)`.
- The verifier enforces the same bound. So a stolen minority of keys from an old
  ensemble cannot certify any position after that ensemble's authority ended.
- Positions at or below `at(k+1)` committed under the old ensemble. The link `k+1`
  committed on a majority of the new ensemble as well, and keeper contiguity puts every
  earlier entry on each keeper that holds it. Every majority of the new ensemble
  therefore meets a holder of the committed prefix through the link. The ranking keeps
  it, and later heads extend it.
- Durability is the admission's job. The joiner admitted itself only after it held
  every entry through `at(k+1)` (section 5.3). Every record committed before the link
  was on two old members, so it is on at least one of the two members that stay, and on
  the joiner. So it has two copies in the new ensemble.

From Lemmas 3–5, any two cuts are consistent. ∎

The hand-off needs no intersection between an arbitrary old majority and an arbitrary new
majority. It rests on the single committed entry sequence, which carries the link itself
(Lemma 1), and on the link committing on a majority of each ensemble. The Lean module
`StreamReconfiguration` proves this composition, and Study 119's `link-outgoing-only`
probe shows the fork TLC finds when the link needs only the old majority.

### 4.9 Checkpoints

A `Checkpoint` is a verifier's state after a stream link. It contains `stream`, `index`,
`digest`, `ensemble`, `epoch` and `at`, together with the journal state it depends on.
Its digest is `SHA-256("logkeeper/checkpoint\0" ‖ …)`.

- A verifier stores checkpoints for itself.
- A consumer that wants a portable mid-chain start pins the 32-byte digest in one of its
  own authenticated records.

The brief asked for *signed* checkpoints. A checkpoint signed by its ensemble verifies
with keys that come from the checkpoint itself, so the signature adds no trust.
Mid-chain trust comes only from having verified the prefix, or from pinning, which is
why this design uses pinned checkpoints (section 17, D4).

### 4.10 Key rotation and revocation

| Operation | How |
| --- | --- |
| Rotate a key | `logkeeper journal enroll` re-enrolls the keeper with its new key, which becomes the keeper's newest `history.keys` entry. Writers, and the repairer for idle streams, see a member key that differs from the roster and append a per-stream `Reconfigure` that changes the key. Its admission is signed with the new key, and the outgoing ensemble certifies it, the rotating keeper signing with its old key. Once no chain on the keeper names the old key, the keeper's metrics report it unreferenced. The operator then removes it from config, and the keeper zeroes it. |
| Revoke a key or retire a keeper | `logkeeper journal retire` appends `Retire`. Writers and the repairer replace the member everywhere (section 5). Heads the key signed earlier stay valid. Lemma 5's bound stops it from certifying anything after its removal. |
| Rotate an attestation key | The same, through `Member.attestation`. |
| Change the journal ensemble | `Reconfigure` links in the journal stream. |

### 4.11 What a consumer configures

One opaque anchor file (`journalTrustAnchor`). Every proof verifies against
`(anchor, StreamId)`.

The following are gone:
- `KeeperKeys`;
- `journal_keys_file`;
- the timed-original trust file;
- every per-stream probe.

### 4.12 Immutable-stream guarantees

| Guarantee | Mechanism | Verifier check |
| --- | --- | --- |
| A stream ID is created at most once. | `StreamId = H(genesis)`, with a fresh nonce and the creator's identity in the genesis (section 4.2). | Hash the genesis and compare it with the ID (Lemma 3). |
| A deleted ID is never recreated. | Re-creation needs the identical genesis, whose members keep the chain through `Delete` forever as the tombstone and refuse. A fresh genesis always yields a fresh ID. | The chain ends in a certified `Delete`. No link may follow it, and no head may exceed `Delete.at`. |
| Committed positions are never reused or rewritten. | Leaves bind `(stream, at, epoch, payload)` in an append-only tree. Keepers never rewrite at or below their head. No minority recovery exists. | Any two cuts are consistent (theorem). |

---

## 5. Writer-driven reconfiguration

### 5.1 One mechanism

`Writer::reconfigure(stream, slot, spare)` runs under the writer's sealed epoch:
- the live writer runs it for its own streams;
- the repairer seals idle streams and then calls the same method (section 5.6).

There is no `Replace` request, no sweep and no seeding step.

### 5.2 Detection

A member is replaced when any of these holds:
- its lane has been unresponsive for `lane_timeout` (default 5 s). Reconfiguration costs
  no fence and no downtime, and every second spent at two copies is risk;
- it answers `NotFound` for a stream whose chain names it. A wiped keeper must take a new
  identity, so this counts as loss;
- the roster retired it;
- its chain key differs from the roster key, which makes it a rotation.

Until then, the writer commits on two members.

### 5.3 Procedure

Writer at epoch `e`, ensemble `[a, b, c]`, member `c` lost:

1. **Spare.** Choose a roster keeper outside the ensemble:
   - first, one in `c`'s zone;
   - else, one in a zone neither survivor uses;
   - else none: the stream stays degraded and is reported as such.

   Ties break by `stream mod n`, so retries choose the same spare. This is
   `placement::spare`, moved from `repair::Roster`.
2. **Join.** `Join { stream, authority }` sends the verified authority from the anchor.
   `d` verifies it and stores a learner. A keeper with a longer chain replies
   `Stale { links }`.
3. **Catch-up while live.**
   - The writer promises `d` at `e`. Learners accept promises, and the proposer does not
     count them.
   - It syncs `d` from the floor. Records come from the writer's retained entries or from
     `Recover` on `a` or `b`.
   - Leaves below the floor come in the same `Sync`. `d` checks them against the newest
     certified head held by the source. No signing round is involved.
   - `d` then gets a **learner lane** that receives every new entry. Lanes are keyed by
     `KeeperId`, up to four per stream during a change.
4. **Barrier.**
   - Once `d` is within one `APPEND_RECORDS` run of the assigned tail, the proposer holds
     new admissions. It holds them; it does not refuse them.
   - When `d` has accepted the whole assigned tail, its reply carries its **admission**
     share. `d` signs the admission only while its ledger is complete and its tail
     equals the assigned tail.
   - The proposer appends `Reconfigure { slot, member d, admission }` at that tail and
     releases admissions. The stall is one round trip to `d`.
   - If `d` does not answer within `RPC_TIMEOUT`, the barrier lifts with no link, and the
     procedure restarts with the next spare.
5. **Commit.**
   - The link is governed by both ensembles. It commits once a majority of `[a, b, c]`
     and a majority of `[a, b, d]` accept it, and a publication covers it. With `c` lost,
     both majorities are `{a, b}`, so the rule costs nothing on the usual path.
   - The second majority is needed when `c` is alive. Otherwise the link can commit on
     `{a, c}` while `b` lags, so neither `b` nor `d` holds it. A seal on `[a, b, d]` that
     reaches only `b` and `d` would then put its own `Seal` link at that chain index.
   - Entries after the link are governed by `[a, b, d]`. The proposer computes commit per
     entry against that entry's ensemble, and commit is prefix-closed.
   - The publication replies carry the link shares. The certificate is piggybacked to
     `a`, `b` and `d`, and `c`'s lane closes.

**Full history before effect.** When the link is inserted, `d` holds:
- every entry through `at`;
- every leaf below its floor;
- the chain.

Keeper contiguity keeps it current from then on. Today a crash between the move and the
seed leaves the spare unseeded. That window no longer exists, because the copy completes
before the move.

| Event | Outcome |
| --- | --- |
| Writer crash before the link | No change. `d` is an orphan learner (section 5.7). |
| Writer crash after some keepers accepted the link | An uncommitted entry. The next seal adopts it if the winning history holds it, otherwise a higher `Sync` supersedes it. `d` is not needed either way. |
| `d` lost before its admission | The barrier lifts and the next spare is tried. |
| `d` lost after its admission | The link still commits on `a` and `b`. The writer then replaces `d`. There are always at least two copies. |
| A second member of the governing ensemble lost | The stream is lost (section 9). |

### 5.4 In-flight appends and the Fenced invariant

A live writer's reconfiguration never fences it:
- entries before the link commit on a majority of the old ensemble;
- entries after it commit on a majority of the new one.

While `c` is down, both majorities are `{a, b}`. The only visible cost is the barrier's
one round trip.

**No committed append is ever reported `Fenced`.** A higher-epoch seal by another
proposer (for example the repairer) falls under the existing rules, now applied per
position with that position's governing ensemble:
- `Fenced` is reported only when a majority of that ensemble fenced the append and no
  lane may hold it;
- the `af9a1dc4` rule, that an unanswered send may hold the record, carries over;
- anything a successor may adopt reports `Unavailable`.

A7 is met: a live writer is never fenced by a move, and the repairer fences only a stream
it judged idle, at most once per move.

### 5.5 Stale proposers and following

- `Seal` carries the proposer's `chain_head`. A keeper that committed a `Reconfigure` after
  it refuses with `Stale { links }`, its committed links after that chain head. The
  proposer verifies those links and moves to the new ensemble. Newer `Seal` links move no
  member, so the keeper promises and the seal's election adopts them: refusing would
  strand a proposer while only one reachable member holds a newer seal's share.
- An old member that comes back is alone, so it cannot form a quorum.
- A seal holds promises from a majority of the ensemble at its `chain_head`, and from a
  majority of every ensemble that a link in the winning history names after it. Each
  time a newly named ensemble adds promises, the proposer re-ranks over all reports.
- A seal installs its `Seal` link with the chosen history in its sync round, and its
  publication round commits it, even at head 0. The sync copies from each target's head:
  every committed prefix is the same on every keeper, and the chosen links the target
  lacks travel before the records they precede.
- So a seal that adopts a history ending after an uncommitted `Reconfigure` promises a
  majority of the new ensemble before appending its own `Seal` link, because the new
  ensemble governs that link. It promises and syncs the joiner if the joiner is
  reachable. The two surviving members alone already form a majority of both ensembles.
  Each pass consumes a link, so the loop is bounded.
- **Locate.** A client that has not seen a stream broadcasts `Chain { stream, from: 0 }`
  to the roster, and adopts the longest chain that verifies against the stream ID.
- **Every committed link is certifiable.** Each keeper keeps its own share of every
  link it commits as a member of the ensemble before it, beside the link in its chain,
  and `Chain` and `Stale` serve it. A client merges the shares that different members
  serve for one link, so any two members that committed a link certify it, even when
  its writer stopped before piggybacking the certificate. A client follows only links
  that verify. The writer also assembles each link's certificate from the shares on the
  publication that commits it and piggybacks it at once. Own shares reach the
  checkpoint row with the chain; a keeper that restarts before that signs its committed
  links again.
- A member can refuse a seal as stale for a `Reconfigure` whose certificate no one has
  assembled yet: its writer stopped after that member committed it and before the
  others did. The member committed it only after a majority of the ensemble before it
  accepted it, so every seal adopts it. The proposer raises its `chain_head` past the
  links that continue its own by digest and seals the same members again; that seal's
  election names the new ensemble, and its sync and publication commit the link on the
  rest, which then sign it. The proposer still takes no member from one keeper.
- `Stale` or `NotFound` from a departed member triggers the same lookup. A keeper cannot
  redirect a client, because the links are verified.
- `follow`, `rebind` and `FOLLOW_LIMIT` are deleted.
- **A2.** A `read` from a keeper that cannot supply `from` falls back to the next keeper,
  without waiting, whenever `from` is at or below a head the client already observed.

### 5.6 The repair daemon

`logkeeper repair --config FILE [--lost UUID]` handles only what a writer cannot: streams
with no live writer, including the journal stream.

1. Probe the roster. A keeper is lost after `lane_timeout_secs` (default 5) or at once
   with `--lost`.
2. Send `List { member: lost }` to every reachable keeper.
3. Skip a stream unless a majority of its governing ensemble answers `Check` with `idle_ms ≥ idle_after_secs × 1000` (default 60 s), and no keeper that answers reports less.
   A keeper that does not answer, including the lost one, is no evidence that the writer is gone, and the repairer's own view never is.
   `idle_ms` is a `StreamView` field: the time since the keeper last accepted a proposer's mutation of the stream.
   Reads, `Create`, `Discard` and a `Join` to an existing copy do not count, and a keeper restart resets it.
4. Seal at `max(promised) + 1` with the repairer identity, using the same `Writer`, then
   call `Writer::reconfigure`. The `Seal` link records the repairer's tenure.
5. Report each stream as `Reconfigured`, `Degraded` (no spare), `Lost`, or `Active` (step 3 skipped it).
6. Send `Discard` to orphan learners and departed copies.

Every commit reaches a majority of the governing ensemble, which overlaps any majority the repairer hears from, so a writer that committed within `idle_after` keeps its stream however the repairer is partitioned from it.
The idle test only decides when to act. If a quiet writer is actually live:
- the repairer's seal fences it;
- none of its committed appends report `Fenced`;
- it re-seals at `current + 1`.

Competing links from the writer and the repairer are entries at different epochs, and
ranking decides between them. The daemon is stateless and has no keys or zones in its
config.

### 5.7 Orphan learners and departed members

`Discard { stream, authority }`: the keeper verifies the authority. If its committed tip
excludes this keeper, and is at least as long as the keeper's own committed chain, the
keeper:
- drops records and leaves;
- keeps the chain;
- marks the stream `departed`.

From then on it refuses everything except chain reads. The caller is untrusted: the
chain is the authority. `List` reports learners and departed copies, flagged.

---

## 6. Batch append and timed originals

### 6.1 Contract

```rust
fn append(&self, stream: StreamId, epoch: Epoch, at: Lsn, records: Vec<Bytes>) -> BoxFuture<'_, Result<Lsn>>;
```

**Outcomes.**
- `Ok(last)`: every record committed at `at .. at+n-1`, and `last = at + n - 1`.
- A definite error (`Fenced`, `Conflict`, `Full`, `TooLarge`, `Trimmed`): no record of
  the batch committed. A definite `Fenced` follows section 5.4 for every record.
- `Unavailable`: any prefix of the batch may have committed, including none or all.
- **Retry.** The identical batch at the same `at` completes it. It returns `last` if the
  records are retained and identical. The keeper verifies the overlap and appends the
  rest. A different record at an overlapping position returns `Conflict`.
- **Prefix commit, not all-or-nothing (A3).** RTDB's group commit is a set of
  independent records and needs no atomicity. Atomicity would cost an entry-boundary bit
  in the WAL, a lane rule against splitting batches, and whole-entry recovery, so it is
  not provided (section 17, D7).
- **Limits.**
  - Each record is at most `max_record_bytes`.
  - The batch is at most 4,096 records. A batch of more than one record is at most
    `max_append_bytes` (default 4 MiB, matching `round_bytes_per_stream`). A lone record
    is bounded only by `max_record_bytes`, which may exceed it.
  - An empty batch returns `Conflict { head }`.
  - Exceeding a limit returns `TooLarge { max }`, where `max` is the limit exceeded.
    No record of the batch commits.
- **Single records.** A single-record append is `vec![payload]`. RTDB's `append_batch`
  becomes this call with `at = head + 1`.

A second verb was rejected, because it would repeat `append`'s fencing, retry and
conflict rules and grow the contract.

### 6.2 Wire, keeper and signing

- `Append { entries }` carries runs of records, timed records and links. A lane coalesces
  pending records up to `APPEND_RECORDS` and `APPEND_BYTES` regardless of batch
  boundaries, exactly as today.
- **One leaf per record.** RTDB proves individual records.
- **Signatures.** One per keeper WAL round, over committed statements (section 4.4).
  None per record, batch or request.
- The hot path stays one accept round plus one publication round.

### 6.3 Timed originals (A4)

- `Writer::append_timed_original(original, payload) -> Inclusion` runs under the calling
  writer's sealed epoch. No session is involved.
- `Writer::prove_timed_original(original) -> Inclusion` works from any reader, including
  after the writer has been replaced, and verifies under the anchor.
- A timed original is its own entry, `Timed { evidence, payload }`. It is never part of a
  batch, because its evidence binds one payload, one position and one cutoff.
- The writer reserves the position as today. Typically that position is `companion + 1`,
  and the companion is an ordinary append.
- The two staging members are named in the evidence. Both must belong to the governing
  ensemble. They are its first two members, so a keeper derives them from its own chain
  and `StageOriginal` stays unchanged.
- Keepers verify samples against the staging members' `attestation` keys taken from
  their own chain. A keeper signs its own sample only under the attestation key its chain
  names for it, and its configured `clock` mount supplies that key.
- A staged original never becomes visible without timely evidence. This rule is
  unchanged.
- The leaf's `timing` carries `exclusive_cutoff_micros`, `receiver_certificate_sha256`,
  `quorum_sync_upper_micros` and `evidence_sha256`. Its inclusion under a cut is the
  proof.
- The following are deleted: `TimedOriginalVerifier`, the trust file, `TimedCommitment`,
  `TimedOriginalProof`, `AppendOriginal`, `SyncOriginal` and `ProveOriginal`. Until the
  consensus keeper is deleted, its own copies of the first four live in
  `stream::consensus::original`.
- A `Reconfigure` barrier waits until no timed reservation is outstanding. A reservation
  whose staging member is lost fails `Unavailable` under the existing supersession
  rules.

---

## 7. Keeper protocol after the change

Everything is in one protobuf schema. The opaque bincode `Authenticated` bodies are
removed.

**Requests.**

| Request | Rule |
| --- | --- |
| `Create { genesis }` | This keeper is a genesis member, and the keys match its enrolled keys. Derives the ID and persists chain `[genesis]`. Idempotent. Refused for a tombstoned or departed copy. |
| `Join { stream, authority }` | Verifies the authority: the genesis digest against the stream ID and each link certificate along the chain from the genesis. A keeper holds no anchor, so the journal links and the genesis keys against the roster are the verifier's to check. Persists a learner. Replies `Joined` or `Stale { links }`. |
| `Seal { stream, epoch, proposal, chain_head, certified? }` | As today, without `ensemble`. Refuses `Stale { links }` when a link this keeper committed after `chain_head` is a `Reconfigure` (section 5.5). Learners accept. |
| `Sync { stream, epoch, floor, from, entries, leaves, head, chain_head, complete, certified? }` | As today, over entries. Its links are the chosen history's from an index at or below the keeper's `chain_head + 1`; links before the first record may sit below `from`. The keeper keeps its committed links, checks that any it repeats are identical, and replaces its uncommitted ones; a Sync with no link drops them. A record takes the epoch of the last `Seal` link before it. `leaves` fills the ledger from its first missing leaf and installs once the root over them and the keeper's own records equals the stored certified head's; leaves are not written to the WAL. A learner's complete reply includes its admission share. |
| `Append { stream, epoch, at, entries, head, chain_head, certified? }` | Requires the promise and `synced`. A synced learner accepts, and the proposer decides what counts. Applies section 4.5. The publication that commits a `Delete` is answered after the stream's files are durably retired. |
| `Trim`, `Check`, `Recover`, `Read` | As today. `Recover` returns entries: the records from `from` and the links after record `from - 1`; a page that stops before the tail leaves the links after its last record to the next page. |
| `Chain { stream, from }`, `Leaves`, `Path`, `Consistency` | Proof reads. Client authorization. Served by any holder, including a lone survivor. `Chain` links carry every share the keeper holds, its own included. |
| `StageOriginal` | Unchanged. |
| `List { cursor, member, max }` | Also lists learner and departed copies. |
| `Discard { stream, authority }` | Section 5.7. |
| `Enrollment` | Answered by the node, not a stream, for any authorized client: `Enrollment { enrolled, admission }`, the keeper's newest history key, attestation key and zone, and its share over `Statement::Admission { previous: [0; 32], member }`, which proves it holds that key. `journal init` builds the anchor from it, and `journal enroll` the `Enroll` link. |
| `Envelope(Vec<Request>)` | Renamed from `Batch`. |

`StreamView` drops `runs`, `ensemble` and `learner`. It adds `chain_tail`, `chain_head`,
`certified` (the newest certified head), `ledger_complete` and `idle_ms`.

**Replies.**
- Every reply to `Seal`, `Sync` and `Append` carries
  `shares: Vec<Certificate>` for its stream from the round that decided it: this
  keeper's share of each statement, each with its statement.
- `Appended` also carries `chain_tail` and an optional admission.
- `Join` is answered `Joined`, `Discard` is answered `Discarded`, and `Recover` is
  answered `Entries { floor, entries, head }`, the entries from its `from`.
- The proof reads answer `Chain { genesis, links }` (certified links from `from`),
  `Leaves { leaves }`, `Path { leaf, path }` and `Consistency { root, path }`, where
  `root` is the root at `earlier`.
- `certified?` is `Certified { head: Certificate, links: Vec<CertifiedLink> }`.

**Deleted requests:**
- `Replace`;
- `Delete` (now a link);
- `AppendOriginal` and `SyncOriginal` (now entries);
- `ProveOriginal` (now `Path`);
- `Authenticated`, together with its `Status`, `Sign` and `Seed` bodies;
- `Describe` is not added: the roster comes from the journal chain. `Enrollment`
  reports only the answering keeper's own entry, for the operator who enrolls it.

**Refusals.** `WrongEnsemble` is replaced by `Stale { links }`. `Departed` is added.

---

## 8. Storage

- **WAL and checkpoint** carry entries. A link frame carries the link. The stream view
  persists `chain_tail`, `chain_head`, the newest certified head and the link
  certificates.
- **Ledger** (`DATA/history/<stream>.leaves`): the framing is unchanged, and it is always
  on. It holds committed leaves only, so no rollback is needed. Departed and deleted
  streams remove it.
- **Chain**: the genesis and every link with the shares held for it live in the stream's
  checkpoint row, beside its view, and in the WAL frames that carried them. A tombstone
  or departed copy keeps its row, so the chain is kept forever at about 300 bytes per
  link with no separate cache file.
- **Round signing** needs no storage. A round's signature is computed after its sync and
  before its replies.

---

## 9. Losing more than a quorum, and salvage (A8)

If two members of the ensemble governing the next entry are lost, the stream is **lost**.
- There is no operator recovery fence, `Recovered` error, `RecoveryEntry` or
  acknowledgement verb.
- Writers get `Unavailable`.
- The repairer reports `Lost`, `logkeeper_streams_lost` rises, and an alert fires.

**What a survivor holds.**
- Its stored certified head, which is the newest one any writer piggybacked to it. That
  head covers every commit up to the last piggyback, at most one `certify_interval`
  plus one commit before the loss.
- Its records and leaves through that head. Every record at or below a certified head is
  committed, even if it lies above the survivor's own published head. A keeper serves
  `Read` and the proof reads above its head through its stored certified head when the
  root over its ledger and its own records there equals the certified root; those leaves
  are derived per read and never stored, so a divergent uncommitted suffix is never
  served.
- The authority.

**Salvage API (`History`, section 10.2).**

| Call | Behaviour |
| --- | --- |
| `survivors(stream) -> Vec<Survivor { keeper: KeeperRef, cut: Cut }>` | Asks every roster keeper holding the stream for its stored certified head, wrapped as a verified `Cut` (no quorum needed). `KeeperRef` is opaque. |
| `salvage_read(stream, keeper, from, max) -> Page` | Reads records from that one keeper, never past its cut's `end`. |
| `salvage_archive(stream, keeper) -> Archive` | That keeper's leaves through its cut, plus the cut and authority. It verifies offline against the anchor. |

**Salvage procedure.**
1. Choose the highest verified cut among the survivors.
2. Read records `[F, end]` from that survivor, where `F` is its floor.
3. Check each record's SHA-256 against its archive leaf.

RTDB's rules R1–R5 apply unchanged. No two survivors can hold different records at or
below a certified size (the theorem), so a mismatch is a fault.

RTDB restores into a successor stream. `create` always returns a fresh ID, so the
lost ID cannot be reused.

**Reclaiming the survivor.** `logkeeper keeper forget --config FILE --stream ID`
(offline) drops the survivor's records and leaves and keeps the chain, marked `lost`. An
operator uses it after RTDB has salvaged the stream.

---

## 10. Final APIs

### 10.1 `journal-contract`

```rust
pub trait Journal: Send + Sync {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;  // idempotent; StreamId = H(genesis)
    fn seal(&self, stream: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>>;
    fn append(&self, stream: StreamId, epoch: Epoch, at: Lsn, records: Vec<Bytes>) -> BoxFuture<'_, Result<Lsn>>;
    fn read(&self, stream: StreamId, from: Lsn, max: usize, wait: Duration) -> BoxFuture<'_, Result<Page>>;
    fn head(&self, stream: StreamId) -> BoxFuture<'_, Result<Lsn>>;
    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;
    fn delete(&self, stream: StreamId) -> BoxFuture<'_, Result<()>>;
}
pub struct Page { pub floor: Lsn, pub records: Vec<(Lsn, Bytes)>, pub head: Lsn }
pub enum JournalError { Fenced { current: Epoch }, Conflict { head: Lsn }, Trimmed { floor: Lsn },
                        TooLarge { max: usize }, Full { floor: Lsn }, NotFound, Deleted, Unavailable, Corrupted }
```

- `Genesis` is an opaque byte string, and `Genesis::stream_id()` hashes it. Its
  structure belongs to `journal-history`, so the reference journals accept any bytes.
- `create` is idempotent: an identical genesis returns the same ID. A genesis whose
  stream was deleted returns `Deleted`.
- `delete` commits a `Delete` link. A writer without an epoch first seals at
  `promised + 1`.
- `Corrupted` means served data failed verification.

**Deleted:**
- the methods `create_immutable`, `require_immutable`, `seal_session`,
  `append_session_batch`, `trim_session`, `trim_checkpoint`, `install_checkpoint`,
  `selected_checkpoint`, `retain_checkpoint`, `checkpoint_custody`, `release_checkpoint`,
  `read_page`, `acknowledge_recovery`, `recovery_fence` and
  `acknowledge_recovery_with_marker`;
- the types `RecoveryFence`, `RecoverySource`, `RecoveryEntry`, `WriterSessionId`,
  `WriterFence`, `CheckpointAnchor`, `CheckpointInstallation`, `CheckpointReceipt`,
  `CheckpointHold`, `CheckpointCustody` and `SealReceipt`;
- `Page::recoveries` and `Page::recovery`;
- the errors `Recovered` and `Unsupported`.

RTDB owns checkpoints, holds, sessions and activation as records.

### 10.2 `journal-history` (new crate `history/`)

The crate is pure. It does no I/O and depends only on `journal-contract`, `sha2` and
`ring`. It contains:
- the Merkle tree: `origin/main`'s paged tree (`7c12cf1e`), made generic over the leaf;
- the archive framing;
- `Anchor`, `JournalId`, `KeeperId`, `Member`, `Ensemble`, `Roster`, `Link`,
  `LinkIndex`, `CertifiedLink`, `Chain`, `JournalChain`, `Statement`, `Share`,
  `Certificate`, `Signer`, `Authority`, `Checkpoint`, `TreeHead`, `Cut`, `Leaf`,
  `Timing`, `Inclusion`, `Consistency`, `Archive`, `Survivor`, `KeeperRef` and
  `ProofError`. `KeeperId` moves here from `stream::wire`, which re-exports it;
- `sign_round(signer, keeper, statements) -> Vec<Share>`, the one round signature
  a keeper makes, with one share per statement in the given order;
- every `verify` method;
- the pure helpers `genesis(journal, creator, nonce, roster_link, ensemble) -> Genesis`
  and `stream_id(&Genesis) -> StreamId`, the latter re-exported from the contract;
- this trait:

```rust
pub trait History: Send + Sync {
    fn anchor(&self) -> &Anchor;
    fn cut(&self, stream: StreamId, size: Lsn) -> BoxFuture<'_, Result<Cut>>;
    fn inclusion(&self, stream: StreamId, at: Lsn, size: Lsn) -> BoxFuture<'_, Result<Inclusion>>;
    fn consistency(&self, earlier: Cut, later: Cut) -> BoxFuture<'_, Result<Consistency>>;
    fn archive(&self, stream: StreamId, size: Lsn) -> BoxFuture<'_, Result<Archive>>;
    fn survivors(&self, stream: StreamId) -> BoxFuture<'_, Result<Vec<Survivor>>>;
    fn salvage_read(&self, stream: StreamId, keeper: KeeperRef, from: Lsn, max: usize) -> BoxFuture<'_, Result<Page>>;
    fn salvage_archive(&self, stream: StreamId, keeper: KeeperRef) -> BoxFuture<'_, Result<Archive>>;
}
```

Every proof is verified before it is returned. RTDB's `JournalTrustAnchor`,
`AuthenticatedCut`, `HistoryInclusion` and `HistoryArchive` wrap `Anchor`, `Cut`,
`Inclusion` and `Archive`. `Anchor::{read, journal, independent_of}` and
`Cut::{verify, journal, stream, end, root, same_prefix}` match RTDB section 4.11,
except that the pure `Anchor::read` takes a reader and RTDB opens the path.

### 10.3 `Writer`

```rust
Writer::new(transport: Arc<dyn Transport>, keepers: impl IntoIterator<Item = KeeperId>, anchor: Anchor) -> Result<Writer>
impl Journal for Writer; impl History for Writer;
async fn Writer::genesis(&self) -> Result<Genesis>        // refreshes the verified journal chain; fresh nonce, placement from its roster
Writer::with_seal_policy(policy) -> Writer
Writer::with_timed_original(max_payload_bytes: usize) -> Writer
Writer::append_timed_original(&self, original: TimedOriginal, payload: Bytes) -> Result<Inclusion>
Writer::prove_timed_original(&self, original: TimedOriginal) -> Result<Inclusion>
Writer::with_lane_timeout(Duration) -> Writer
Writer::with_certify_interval(Duration) -> Writer
Writer::reconfigure(&self, stream: StreamId, slot: usize, spare: KeeperId) -> Result<()>
Writer::reconfigure_lost(&self, stream: StreamId, lost: KeeperId) -> Result<Reconfiguration>  // Reconfigured | Degraded | Lost; spares from placement::spare
Writer::enroll(&self, epoch: Epoch, member: Member, zone: String) -> Result<()>  // journal stream, under the writer's sealed epoch
Writer::retire(&self, epoch: Epoch, keeper: KeeperId) -> Result<()>
Writer::stats(&self) -> WriterStats
```

`keepers` gives the addresses known from `journal_url`. The roster itself comes from the
journal chain.

Deleted: `bind_ensemble`, `create_in`, `with_authentication`, `keeper_keys`,
`seed_authenticated` and `require_authenticated`.

---

## 11. RTDB alignment

| Requirement | Where it is met |
| --- | --- |
| A1: authority records take no consumer position | Section 3 |
| A2: read fallback | Section 5.5 |
| A3: `append_batch` prefix-committed, identical retry, `Conflict` on overlap | Section 6.1 |
| A4: timed originals without sessions | Section 6.3 |
| A5: create-once, never reused | Sections 4.2 and 4.12. IDs are content-addressed. RTDB builds the genesis (`Writer::genesis()`), appends the database-to-genesis mapping to its control stream **before** calling the idempotent `create(genesis)`, and re-creates any recorded genesis on restart. The control stream's own genesis and ID go in the RTDB binding (an RTDB-side change the coordinator accepted). |
| A6: one opaque anchor with `journal`, `independent_of`, `verify` | Sections 4.1 and 10.2 |
| A7: seal identity; at most one fence per move | Sections 5.4 and 5.6 |
| A8: survivor-certified heads, `certified_cut`, salvage reads and archive, `survivors` | Sections 4.4 and 9. RTDB's `certified_cut` is `survivors()[i].cut`. |
| H1–H9 | Section 13 |

---

## 12. Operations

### 12.1 Configuration

Keeper (`logkeeper keeper --config FILE`):

```json
{ "keeper": "UUID", "journal": "UUID", "zone": "eu-north-1a",
  "listen": "0.0.0.0:5448", "metrics_listen": "127.0.0.1:9448", "data": "/var/lib/logkeeper",
  "tls": { "certificate": "PATH", "private_key": "PATH", "ca": "PATH" },
  "history": { "keys": ["/etc/logkeeper/history-2026-11.pk8"] },
  "clock": { "...": "existing timed-original clock mount, without trust_file" },
  "clients": ["urn:logkeeper:client:NAME"], "writers": ["urn:logkeeper:client:NAME"],
  "limits": { "stream_quota_bytes": 8589934592, "max_record_bytes": 33554432,
              "round_bytes_per_stream": 4194304, "round_requests": 64 } }
```

- The last key in `history.keys` is the keeper's newest key, the one used after
  rotation. A key equal to the TLS key or the attestation key is refused.
- The `authenticated` section, `keys_file` and `signer_pkcs8_file` are removed.

Repairer:

```json
{ "tls": {...}, "journal_url": "...", "anchor": "PATH", "lane_timeout_secs": 5, "idle_after_secs": 60, "probe_secs": 1,
  "metrics_listen": "127.0.0.1:9449" }
```

`metrics_listen` is optional. When set, the repairer serves the gauges and the counter of section 12.3 there. A
stream that a pass left alone because a holder was active counts as pending until a later pass acts on it, so
`logkeeper_repair_pending` stays above zero for a stream that no writer ever repairs.

Consumer: `journalUrl` (named entries, spares included) and `journalTrustAnchor`.

### 12.2 Operator CLI

| Command | Purpose |
| --- | --- |
| `logkeeper keeper --config FILE` | Serve the writer-driven keeper. The config sniffing that selected the consensus keeper and the `--log-format` flag, which only configured the consensus keeper's logging, are deleted. |
| `logkeeper keeper inspect --config FILE [--stream ID] [--json]` | Offline. Streams with view, role and chain tip. For one stream: its chain, view, ledger and certified head. |
| `logkeeper keeper verify --config FILE [--json]` | Offline. WAL, pack and index checksums; ledger roots against certified heads; chain certificates. |
| `logkeeper keeper forget --config FILE --stream ID` | Offline. Reclaims a lost stream's survivor copy (section 9). The copy is lost when its records are dropped while its chain still names the keeper, which a `Discard` never leaves, so the mark needs no stored state; `inspect` and `logkeeper_streams{role="lost"}` derive it. |
| `logkeeper journal init --url URL --tls DIR --out ANCHOR` | Once per journal. `URL` may omit the keeper UUIDs (`HOST:PORT` entries), since keepers mint their identities on first boot: init learns each UUID from the keeper's mutually authenticated certificate. Builds the journal genesis from the first three keepers' `Enrollment` replies, each with its admission, creates the journal stream on them, writes the anchor file (never over an existing one) and prints the named journal URL. `DIR` holds a writer's `certificate.pem`, `private-key.pem` and `ca.pem`. The Terraform module runs it through `deploy/init-journal.sh` and publishes `journal_url` and `anchor` (section 12.6). |
| `logkeeper journal enroll\|retire --config FILE --keeper UUID` | Roster changes and key rotation (section 4.10). |
| `logkeeper repair --config FILE [--lost UUID]` | Section 5.6. |
| `logkeeper dev [--keepers 3] [--timed [--clock-offset-file PATH]] --dir DIR [--principal URI]...` | H7. Starts loopback keepers and writes `url`, `anchor` and client credentials (`DIR/clients/NAME/`) to `DIR`. `--timed` commissions a signed test clock when initializing a fresh directory. Subsequent runs reuse the directory and its anchor mode. A configured offset file is read on each sample. Built with feature `testing`. |

Deleted:
- `admin`, `fence`, `recover`, `dump-segment`, `debug-bundle`, `clear-quarantine` and
  `salvage` (consensus);
- every `ordered` subcommand;
- the positional classic server mode.

### 12.3 Metrics and alerts

The keeper serves Prometheus text on `metrics_listen`. The exporter moves from consensus
to `src/stream/keeper/metrics.rs` before consensus is deleted.

| Keeper metric | Type |
| --- | --- |
| `logkeeper_wal_round_seconds` (sync and round signature included) | histogram |
| `logkeeper_wal_uncheckpointed_bytes`, `logkeeper_wal_uncheckpointed_limit_bytes` | gauge |
| `logkeeper_disk_free_bytes`, `logkeeper_disk_total_bytes` | gauge |
| `logkeeper_requests_total{kind, outcome}` | counter |
| `logkeeper_streams{role = member \| learner \| departed \| deleted \| lost}` | gauge |
| `logkeeper_stream_quota_used_ratio_max` | gauge |
| `logkeeper_ledger_incomplete_streams` | gauge |
| `logkeeper_certified_lag_records_max` (head minus stored certified size) | gauge |
| `logkeeper_corrupt_total` | counter |
| `logkeeper_history_keys{state = newest \| referenced \| unreferenced}` | gauge |

The repairer exports the gauges `logkeeper_repair_keepers_lost`,
`logkeeper_streams_degraded`, `logkeeper_streams_lost` and `logkeeper_repair_pending`,
and the counter `logkeeper_reconfigurations_total{outcome}`. `Writer::stats()` gives the
degraded streams, the reconfigurations in progress, done and failed, the barrier stalls
and the certification lag. RTDB exports these.

**Alerts** (`deploy/prometheus/logkeeper-alerts.yml`, replacing all 31):

| Alert | Condition |
| --- | --- |
| `LogkeeperKeeperDown` | Scrape down for 2 min. |
| `LogkeeperFsyncSlow` | p99 `wal_round_seconds` > 50 ms for 10 min. |
| `LogkeeperNotAccepting` | Uncheckpointed bytes > 90 % of the limit for 5 min. |
| `LogkeeperDiskHeadroomLow` / `Critical` | Free space < 20 % / < 10 %. |
| `LogkeeperStreamNearQuota` | `quota_used_ratio_max` > 0.9. |
| `LogkeeperCorruption` | `increase(corrupt_total[1h]) > 0`. |
| `LogkeeperStreamsDegraded` | `streams_degraded > 0` for 30 min. |
| `LogkeeperStreamLost` | `streams_lost > 0`. Page. |
| `LogkeeperRepairStuck` | `repair_pending > 0` for 1 h. |
| `LogkeeperCertificationLagging` | `certified_lag_records_max` > 10,000 for 10 min. Salvage would lose more than intended. |

The Grafana dashboard is rebuilt on these series.

### 12.4 Durability module

- `src/server/durability.rs` (`SyncMode`, the process mode, `sync_file`) merges into
  `src/stream/keeper/durability.rs` before the classic server goes.
- The keeper's timed-original mount is `ClockConfig` (the `clock` section), with no trust
  file: the attestation keys come from chains. The trust-file `TimedOriginalConfig` and
  its `authority()` survive only in `stream::consensus::original`, for the consensus
  keeper's `TimedAuthority`, and go with it.

### 12.5 CI for the surviving proofs

Add a `proofs` job to `.github/workflows/test.yml`, pinned to the toolchains in
`verification/verus/README.md` and `verification/lean/lean-toolchain`.

| Step | Command and scope |
| --- | --- |
| Verus | `python3 verification/verus/run.py --verus $VERUS stream_keeper stream_proposer stream_wal stream_chain prefix_agreement` |
| Lean | `lake build` of `Logkeeper.DurableAcceptor`, `Logkeeper.PrefixAgreement`, `Logkeeper.JournalRefinement`, `Logkeeper.Kernel` and every `Logkeeper.Stream*`, plus `run_stream_traces.py` and `run_stream_io_controls.py` |
| TLA+ | TLC on `verification/119-stream-journal/StreamJournal.tla` and its P4 configurations via `run.py`. The negative controls must fail. |
| Wire | `verification/check_journal_wire.py` and `verification/simulation/controls.py` |

The `consensus_trace_ci` job and `consensus-qualification.yml` are deleted with
consensus.

### 12.6 Deployment

Keepers mint their UUID and history key on first boot, beside the journal on the
instance store: a lost disk is a new keeper. The Terraform module
(`deploy/terraform/logkeeper-cluster`) therefore cannot name them. It outputs
`journal_init` (the unnamed `keeper_endpoints`, two SSM parameter names and an
initializer policy). `deploy/init-journal.sh` runs `logkeeper journal init` once with
a writer's credentials and writes the named URL and the anchor to the parameters, which
it refuses to overwrite. After a refresh the module outputs `journal_url` and `anchor`
(base64); both are null before.

---

## 13. Public test harness (H1–H9)

### 13.1 Module

`logkeeper::stream::testing`, behind feature `testing`, replaces `consensus-testing`.

| # | API |
| --- | --- |
| H1 | `Cluster::start(Options { keepers: 3, spares: n, zones, limits, principals })`: in-process keepers on loopback TLS, with a generated CA, identities and history keys. `journal init` runs, giving an anchor file. Also `url()`, `anchor()`, `credentials(principal)` and `journal(principal) -> Writer`. |
| H2 | `Cluster::in_memory(Options)`: the same API over an in-memory `Transport`. Deterministic and socketless, with a seed. It replaces `MemoryJournal` and `FileJournal` wherever batch, timed or history calls are needed. |
| H3 | `stop(k)`, `restart(k)`, `wipe(k)` (new identity), `partition(principal, k)`, `heal()`, `slow(k, delay)`, `repair_now(lost) -> Report`, and `move_stream(stream)`. Keepers never talk to each other, so a partition separates a client principal from a keeper. `move_stream` seals with a second identity and reconfigures, so the active writer sees one `Fenced`. Faults sit between the harness's journals and the keepers, over TLS and in memory alike. |
| H4 | `Options::timed()` installs a test clock authority, receiver certificate and attestation keys. Also `shift_timed_clock(micros)` and `late_sample()`. |
| H5 | `foreign_anchor()`; a second `Cluster` started with `Options::independent()` for control-versus-application independence; `tamper(&mut Archive \| &mut Cut)`. |
| H6 | `FaultJournal<J: Journal>` (and `History` when `J` serves it): `inject(Call, Fault)` and `inject_at(Call, n, Fault)` inject `Delay`, `Unavailable`, `DropReply` (issued, then `Unavailable`), `Fenced`, `Conflict` or a regressing `head()` at chosen calls. |
| H7 | `logkeeper dev` (section 12.2). It uses `Cluster::start` and persists to `--dir`. |
| H8 | `journal_contract::conformance::run` passes against both `Cluster::start` and `Cluster::in_memory`: `Cluster::conformance()` on a cluster started with `Options::conformance()`. |
| H9 | `lose(&[k])` leaves survivors holding their stored certified heads. `uncertified_tail(stream, n)` commits `n` appends and suppresses the piggyback. `forge_certified_head(k, stream)` writes an invalid head into one keeper's view. |

`Cluster` also gives `metrics_address(k)` (section 12.3), `config_file(k)` for the
offline CLI, `data_directory(k)`, `genesis(nonce)` and `rotate_key(k)`. In memory the
keepers keep their WAL in a temporary directory; a seed fixes every identity, key and
the journal ID.

### 13.2 Mapping from `consensus::testing::LocalCluster` (74 RTDB sites)

| Old | New |
| --- | --- |
| `start`, `start_authenticated` | `start` |
| `start_spared`, `start_timed`, `start_parking` | the `spares`, `timed` and `limits` options |
| `journal_config`, `placement_config`, `journal` | `url`, `anchor`, `journal` |
| `rotate_authentication_key` | `rotate_key` |
| `stop`, `restart`, `directory`, `shift_timed_clock`, `spares`, `keepers` | same names |
| `recover_stream` | `lose` plus RTDB salvage (no minority recovery) |

No replacement: `start_replicated_catalog`, `start_independent_catalog`,
`start_five_voters`, `catalog`, `catalog_voters`, `voters`, `admin`, `enable_offload`,
`finalize_version`, `timed_verifier` and `timed_verification_keys`.

---

## 14. Names

One name per concept, in code, docs and on the wire:

| Concept | Name | Replaces or conflicts with |
| --- | --- | --- |
| unit of acceptance | **entry** (`Entry`) | `timed::Entry` (ordinary or timed), now the general enum |
| node-level multi-request frame | **envelope** (`Envelope`) | `Request::Batch` / `Reply::Batch`, which collide with batch append |
| records of one `append` | **batch** | — |
| signed Merkle statement | **tree head** (`TreeHead`); with a size cut: **cut** (`Cut`; RTDB `AuthenticatedCut`) | `authenticated::Head`, which collides with head as an LSN; `SignedHead` |
| authority sequence | **chain**, **link** (`Chain`, `Link`, `LinkIndex`) | consensus authority chain and revision (deleted) |
| proof's authority bundle | **authority** (`Authority`) | consensus `Certification` |
| fleet trust root | **anchor** (`Anchor`; RTDB `JournalTrustAnchor`) | `KeeperKeys`, `CatalogRoot`, `keys_file`, `journal_keys_file` |
| journal identity | **`JournalId`** | `KeeperKeys.journal`, `Head.journal`, `catalog`, `TimedCommitment.catalog` |
| stream identity | **`StreamId` = genesis digest** | consumer-chosen IDs, `create_immutable` |
| ensemble change | **reconfigure** | `Replace`, `Replacement`, `Sweep`, `sweep_idle`, `Outcome::Repaired`, "move" |
| non-member copy | **learner** | "replacement keeper", "new member" |
| candidate outside the ensemble | **spare** | — |
| enrolled keepers | **roster** (`Roster`, from the journal chain) | "fleet", "cluster", "inventory", repair `Roster` built from config |
| one keeper's signature item | **share** (`Share`) | `HeadSignature` |
| majority of shares | **certificate** (`Certificate`) | "quorum signature" |
| joiner's attestation | **admission** | — |
| leaf transfer | part of **sync** | `Seed`, `seed_authenticated`, `seed_repaired`. "Seed" now means only a simulation seed. |
| a keeper's private history key | **signer** (`Signer`) | — |
| proofs module | **history** (crate `journal-history`, `DATA/history/`) | `stream::authenticated`, `DATA/authenticated/`, `AuthRequest` |
| timed fields | `exclusive_cutoff_micros`, `receiver_certificate_sha256`, `quorum_sync_upper_micros`, `evidence_sha256` (RTDB names) | `TimedOriginal.exclusive_journal_cutoff_micros`, `original_receiver_certificate_sha256`, `TimedOriginalProof.original_quorum_sync_upper_micros` |
| majority size | one **`QUORUM`** in `proposer::decision` | duplicate `authenticated::keys::QUORUM` |
| idle-stream repair process | **repairer** (`logkeeper repair`) | "sweeper" |
| recovery from a survivor | **salvage** | consensus `keeper salvage` (a different, deleted thing) |

Other inconsistencies found:
- "Sweep" names both `keeper/sweep.rs` and `proposer/sweep.rs` (replacement) and memory
  reclamation in the docs. Both files are deleted.
- `StreamView.learner` is stored state but derivable from the chain. It is dropped.
- `Seal`, `Create` and `Delete` carry `ensemble: [KeeperId; 3]` while other requests are
  keyed by stream alone. `chain_head` now does the ensemble check.
- `target-journal.md` says a head is valid when "two members of the ensemble it names"
  sign it "against `KeeperKeys`", while the consensus doc says "while its roster is
  current". Section 4.6 is now the single rule.
- `AuthReply::Unsupported` and `JournalError::Unsupported` exist only for feature
  negotiation. Both are deleted, because there is one mode.
- RTDB section 4.10 says `create` uses the URL's default ensemble. In this design
  placement comes from the roster (section 4.2), so RTDB's text needs that one-line
  change.

---

## 15. What becomes deletable, and in what order

### 15.1 Deletable once this lands

**Writer-driven code:**
- `src/stream/proposer/sweep.rs` and `src/stream/keeper/sweep.rs`, with `Sweep`,
  `SweepError`, `Replacement` and `sweep_idle`;
- `Request::Replace` and `Reply::Replaced`;
- in `keeper/rules.rs`, with their Verus laws in `stream_keeper`: `may_replace`,
  `decide_replace`, `ReplaceDecision`, `install_ensemble` and the `WrongEnsemble` checks;
- `EpochRun`, `runs`, `valid_epoch_run` and `epoch_run_contains`;
- `StreamView.ensemble` and `StreamView.learner`;
- `Request::Delete` and the ensemble fields of `Seal` and `Create`;
- `Request/Reply::Authenticated`;
- `src/stream/authenticated/protocol.rs` (bincode);
- `authenticated/keys.rs`: `KeeperKeys`, `TrustedKeeper`, `verify_quorum`, `accepts` and
  `digest`;
- `AuthRequest::{Status, Sign, Seed, …}`, `AuthReply::{Missing, Unsupported}`,
  `ProofError::CatalogHistory` and `Archive::recertify`;
- in `Writer`: `bind_ensemble`, `create_in`, `follow`, `rebind`, `FOLLOW_LIMIT`,
  `with_authentication`, `keeper_keys`, `seed_authenticated` and
  `require_authenticated`;
- `AppendOriginal`, `SyncOriginal`, `ProveOriginal`, `TimedCommitment`,
  `TimedOriginalVerifier`, `TimedOriginalProof`, the timed `trust_file` and
  `TimedOriginalConfig::authority`;
- in repair: `repair_lost`, `seed_repaired`, `Outcome::{Repaired, AlreadyRepaired}` and
  the config fields `keepers[].zone` and `keys_file`.

**Contract:** everything listed in section 10.1.

**Config:**
- the keeper's `authenticated` section;
- `keeper-keys.json`;
- the repairer's `keys_file`;
- RTDB's `journal_keys_file`.

**Docs:**
- `writer-driven-repair.md` and `writer-driven-authenticated.md` fold into
  `target-journal.md`, which is rewritten from this spec;
- the target-journal sections "Immutable consensus histories" and "Legacy consensus
  recovery acknowledgement" are deleted.

### 15.2 Deletion order (from the deletion audit)

Every step leaves the tree green.

1. **Merge** `writer-driven/land` into `main`.
2. **Move durability** (section 12.4).
   - **2a (inserted here):** move the Merkle tree and the archive framing into the
     `history/` crate (P1). Use `main`'s paged `consensus/authenticated/tree.rs`, made
     generic over the leaf. Consensus then imports them, so they survive step 5.
3. **Delete `ordered`:**
   - `src/ordered*`, the `ordered` CLI and the `ordered-daemon` feature;
   - the ordered tests;
   - the Verus areas `ordered_*`;
   - the Lean modules `Ordered*`, `LeaseReducer`, `Reducer`, `SelectionFence` and
     `DisposalLease`, with `run_ordered_*`, `run_reducer_refinement.py` and
     `run_selection_fence.py`;
   - prune `verification/link/`.
4. **Delete classic:** `src/client`, `src/server`, `src/protocol*`, `src/history.rs`,
   `src/local.rs`, `src/records.rs`, `src/endpoint.rs` and `src/error.rs`, the positional
   mode, and the `simulation` feature.
5. **Delete consensus**, in four commits:
   1. `src/stream/consensus/**` and the dependencies `openraft`, `object_store`,
      `bincode`, and `rcgen`/`tempfile` unless `testing` keeps them;
   2. the consensus tests and `verification/measure/consensus_streams.rs`;
   3. `deploy/consensus`, the 31 alerts and their panels, `consensus-qualification.yml`,
      `consensus_trace_ci` and `docs/authenticated-log.md`;
   4. TLA+ `CatalogStream`, `EpochLeases`, `RecoveryRF5`, `Relocation` and
      `ScopedSessions`, with their `.cfg` files; Lean `ConsensusAdditions`,
      `LeaderJournal`, `RecoveryCertificate`, `VoterSlotHeader` and `VoterTransport`;
      Verus `consensus_*`, `mirrored_voter_media`, `receipt_signatures` and
      `rotation_slot_evidence`.
6. **Archive the ordered-era studies** under `verification/archive/`. Keep studies 29,
   118 and 119, `target-journal.md`, `check_journal_wire.py` and
   `simulation/controls.py`.

Steps 3–6 run in parallel with P2–P8, on disjoint trees. The exceptions are
`src/main.rs`, `Cargo.toml` and `.github/workflows/test.yml`, which have one owner per
wave (section 16).

---

## 16. Implementation plan

**Conventions.**
- "∥" marks pieces that can run in parallel without file conflicts.
- Simulations read `LOGKEEPER_SIM_FIRST_SEED` and `LOGKEEPER_SIM_SEEDS`. CI runs the
  default range, and a nightly job runs seeds 0..4096.
- A failing seed is pinned as `seed_<n>_<event>` in the same module.

### Wave 0 (sequential, small)

**P0. Wire types.**
- Files: `src/stream/wire.rs`, `src/stream/codec.rs`, `src/stream/codec/*`.
- Scope: `Request`, `Reply`, `Refusal`, `Entry`, `StreamView`, `Share` and `Envelope`,
  re-exporting `history` types.
- Tests: codec round trips for every message; frame limits; refusal of an empty or
  nested `Envelope`.

### Wave 1 (∥)

**P1. Contract and the `history` crate.**
- Files: `contract/**`, `history/**` (new), and the workspace `Cargo.toml` (sole owner in
  this wave).
- Conformance tests on `MemoryJournal` and `FileJournal`:
  - batch prefix semantics and identical retry;
  - an overlap conflict;
  - an empty batch;
  - `create(genesis)` is idempotent; distinct geneses give distinct IDs; a deleted ID
    stays deleted; `stream_id` matches between the contract and `journal-history`.

  The history checker gains batch operations.
- `history::tests`:
  - journal chain enroll, retire and rotate;
  - a genesis whose digest does not match the ID;
  - genesis keys not matching the roster;
  - under-quorum, duplicate, outsider and forged shares, and a bad round path;
  - a link after `Delete`; a non-increasing `Seal`; a two-slot `Reconfigure`; a bad
    admission;
  - a head under an old link with `size > next.at`;
  - a leaf epoch outside its `Seal` interval;
  - consistency across a reconfiguration;
  - archive framing; checkpoint resume; `Anchor::independent_of`.

**P2. Keeper.**
- Files: `src/stream/keeper/{mod, rules, state, wal, wal_bytes, wal_layout, checkpoint, checkpoint_bytes, ledger, memory, durability, tests, tests/*}`.
- Scope: entries, link rules, round signing and shares, the stored certified head, the
  content-addressed `Create`, `Join`, `Discard`, the `Delete` link with
  erasure, `idle_ms`, the timed entry checked against chain attestation keys, and the
  move of `SyncMode`.
- Tests:
  - one rule test per row of section 7 and per rule of section 4.5;
  - shares verify, and a statement's path matches its round;
  - a keeper never signs an uncommitted head;
  - crash and replay of link frames and certified heads;
  - `Create` derives the same ID as the writer and refuses a genesis with wrong keys;
  - a learner accepts appends;
  - a departed copy refuses everything except chain reads;
  - a tombstone refuses `Create`.
- Verus: `stream_keeper` with new laws, and the new area `stream_chain` (accept rule,
  sign-only-committed, publication cut).

**P3. Proposer and writer core.**
- Files: `src/stream/proposer/{mod, append, recovery, driver, head, mutation, read, ticket}` and `src/stream/writer/{mod, append, head, read, recovery, decision, tests/*}`.
- Scope:
  - batches and entries in lanes; lanes keyed by `KeeperId`; per-entry ensembles;
  - the `Seal` link in seal's sync and publish rounds;
  - certificate assembly from shares, the piggyback, and the trailing idle piggyback;
  - `Writer::genesis` and idempotent `create(genesis)`; locate and follow via verified
    chains.
- Tests:
  - batch prefix outcomes under lost replies;
  - the `Seal` link commits in the publish round (request count unchanged);
  - a certified head forms without extra requests;
  - piggyback rate limit; idle trailing piggyback;
  - all existing `Fenced` invariant tests, including
    `an_append_fenced_on_retry_after_a_lost_reply_is_unavailable`;
  - record-then-create: a crash before or after `create` followed by a re-create of the
    recorded genesis yields exactly one stream;
  - a replayed genesis of a deleted stream is refused.
- Verus: `stream_proposer` with the ranking key `(synced, tail, chain_tail)`.

**P4. Formal models.**
- Files: `verification/119-stream-journal/**`, `verification/lean/Logkeeper/Stream*` and
  `verification/verus/stream_chain`.
- TLA+, in `StreamJournal.tla`:
  - new actions: links, `Reconfigure` with a learner lane, barrier and admission,
    `Sync` adoption of pending links, and the head-share piggyback;
  - invariants: `NoFork`, `HeadsConsistent`, `NoCommittedFenced`,
    `TwoCopiesAfterChange`, and `SurvivorCertifiedCommitted` (a stored certified head
    never exceeds the committed prefix);
  - negative controls: no barrier; sign the tail instead of the head; a head under an old
    link with `size > next.at`; a seal that ignores `chain_tail`;
  - specification probes, which must also fail: `link-outgoing-only` (a `Reconfigure`
    link committed by the old ensemble alone, against section 5.3) and
    `seal-chain-head-only` (a seal promised only by its chain-head ensemble, against
    section 5.5).
- Lean: `StreamReplacement` becomes `StreamReconfiguration`, refining `PrefixAgreement`
  over entries.

**Deletion steps 1–2.** Merge and the durability move, owned by the landing agent.

### Wave 2 (after P0–P3)

**P5. History serving and salvage.**
- Files: `src/stream/writer/history.rs` (renamed from `authenticated.rs`); delete
  `src/stream/authenticated/*` after moving its contents to `history/`.
- Tests:
  - every `History` method;
  - proofs across a reconfiguration and a rotation;
  - lying leaves give `Corrupted`;
  - `survivors`, `salvage_read` and `salvage_archive` after losing two keepers;
  - a salvage cut is within one `certify_interval` of the last commit.
- Runs ∥ P6–P7 if P3 leaves `writer/mod.rs` with its module lines in place.

**P6. Reconfiguration.**
- Files: `src/stream/proposer/reconfigure.rs`, `src/stream/writer/reconfigure.rs` and
  `src/stream/placement.rs` (all new), plus `writer/tests/reconfigure.rs`.
- Tests:
  - every row of the table in section 5.3;
  - in-flight appends across the link, with neither `Fenced` nor `Unavailable`;
  - the barrier stalls one round;
  - a stale proposer on the old ensemble;
  - a second loss reports `Lost`;
  - key rotation;
  - reconfiguration of the journal stream.
- Simulation: new `keeper/simulation/reconfigure.rs::seeded_reconfiguration`, seeds
  0..64. Required coverage:
  - `live reconfigure under load`
  - `joiner lost during catch-up`
  - `joiner lost after admission`
  - `writer crash with pending link`
  - `repairer races live writer`
  - `stale proposer on old ensemble`
  - `second loss is lost`
  - `key rotation`
  - `lane timeout under load`
  - `batch across reconfigure`

**P7. Timed originals on entries.**
- Files: `src/stream/timed.rs`, `src/stream/writer/timed.rs` and
  `src/stream/transport/timed_original.rs`.
- Tests:
  - a timed entry is never coalesced with a batch;
  - samples verify against chain attestation keys;
  - `prove_timed_original` works after writer replacement;
  - the barrier waits for an outstanding reservation.

**P8. Transport.**
- Files: `src/stream/transport.rs` and `src/stream/transport/{mux, tests}.rs`.
- Scope: `Envelope`; the roster from the journal chain; named URL entries.
- Tests: transport suite; a client starts with one keeper unreachable.

### Wave 3 (after P5–P8)

**P9. Repairer.**
- Files: `src/stream/repair.rs`, `src/stream/repair/{daemon, tests}.rs`,
  `src/stream/keeper/simulation/repair.rs` and the `repair` branch of `src/main.rs`.
- Tests: idle threshold; `Discard`; `Lost` and `Degraded`; journal-ensemble repair.
- Simulation: `seeded_keeper_loss_repair` rewritten, seeds 0..48. It keeps its existing
  coverage and adds `orphan learner discarded`.

**P10. Harness and CLI.**
- Files: `src/stream/testing.rs` (feature `testing`), `src/main.rs` (`keeper`, `inspect`,
  `verify`, `forget`, `journal`, `dev`) and the `tests/` integration tests.
- Tests: a self-test per H1–H9 item; conformance against `start` and `in_memory` (H8);
  CLI tests on a stopped keeper's directory.

**P11. Observability.**
- Files: `src/stream/keeper/metrics.rs`, a hook in `keeper/mod.rs` (after P2),
  `deploy/prometheus/logkeeper-alerts.yml` and `deploy/grafana/logkeeper.json`.
- Tests: series scraped from `Cluster`; `promtool test rules`.

**P12. Docs and CI.**
- Files: `verification/target-journal.md` (rewritten); delete the two notes;
  `.github/workflows/test.yml` (`proofs`, section 12.5).
- Simulation: the publication simulation (44 seeds) is extended with batches and
  certificates. Coverage adds `certified head piggybacked` and `lone survivor salvage`.

### Conflict map

| Pieces | Shared file | Rule |
| --- | --- | --- |
| P2, P11 | `keeper/mod.rs` | P11 after P2. |
| P3, then P5 and P6 | `writer/mod.rs`, `proposer/append.rs` | P3 first. After that, P6 owns `append.rs` (the barrier). |
| P1, deletion steps 3–6 | `Cargo.toml` | One owner per wave. |
| P8–P10, deletion steps 3–5 | `src/main.rs` | P10 owns the final shape. The deletion steps only delete branches. |
| P12, deletion step 5 | `.github/workflows/test.yml` | Deletion step 5 removes the consensus jobs, then P12 adds `proofs`. |

---

## 17. Owner decisions

- **D1 (decided). Content-addressed IDs, no registry.** `create()` returns
  `StreamId = H(genesis)`, and uniqueness rests on collision resistance. This removes a
  second consensus protocol from a journal whose whole point is having none.

  A registry provided three properties that this design gives up. None of them is
  needed:
  1. **Uniqueness without a hash assumption at 128 bits.** A malicious *authorized
     creator* could search about 2^64 geneses for two with one ID. That creator already
     controls both streams' contents, so the attack gains nothing.
     - Widening `StreamId` to 256 bits would remove the assumption, at 16 more bytes per
       request and WAL frame. Kept at 128.
  2. **Consumer-chosen, deterministic IDs.** RTDB now records each
     database-to-`StreamId` mapping in its fenced control stream, and keeps the control
     stream's own ID in its binding beside the anchor.
  3. **Creation idempotent across a client crash.** Not lost after all. The consumer
     computes the ID first, records the genesis, then calls the idempotent
     `create(genesis)` (section 4.2).
- **D2 (decided).** Obsolete: no claims and no ballots remain.
- **D3. Authentication is always on.** Cost: one SHA-256 per record, one ledger append
  per record, and one signature per keeper round. It removes the per-keeper mode,
  `Unsupported` and `require_authenticated`.
- **D4. Checkpoints are pinned, not signed** (section 4.9).
- **D5 (decided). Detection.**
  - A live writer reconfigures after a lane has been unresponsive for `lane_timeout`
    (default 5 s).
  - The repairer handles streams that a majority of their ensemble reports idle for `idle_after` (default 60 s).
  - A writer-replacement timeout is RTDB's policy, so Logkeeper has none.
  - Cost of the short timeout: a lane outage longer than 5 s copies the stream to a
    spare, which is bounded by the stream's retained bytes. The copy needs no fence and
    no downtime, so it is the right trade against time spent at two copies.
- **D13 (decided). Record, then create.** `create(genesis)` is idempotent and the ID is
  computable in advance, so orphans cannot occur and there is no sweeper.
- **D6. `certify_interval = 10 ms`.** This bounds salvage loss to about 10 ms of commits,
  for about 1 KB per stream per interval. `0` piggybacks on every request; larger values
  save bandwidth.
- **D7. Batches commit as a prefix, not all-or-nothing.** This matches A3 and the
  existing lanes. All-or-nothing would add an entry-boundary WAL bit, a no-split lane
  rule and whole-entry recovery, and RTDB says it never needs it.
- **D8. Shares sign the committed head, not the accepted tail.** The reasons are in
  section 4.4. A8 is still met, with one round of lag.
- **D9. The barrier, not joint commit.** The barrier stalls admission for one round trip
  at a switch. Joint commit (old majority plus joiner) avoids the stall, but a joiner
  lost after accepting the link would then wedge the stream until a new epoch.
  - The `Reconfigure` link itself still needs a majority of both ensembles (section
    5.3). That rule never needs the joiner: the two members that stay satisfy it.
- **D10. The repairer may fence a quiet live writer.** This is safe. Preventing it
  would need a liveness lease, which the design excludes.
- **D11. Timed proofs are `Inclusion`.** `TimedCommitment` and `TimedOriginalProof` go,
  so RTDB's settlement code takes an `Inclusion`.
- **D12. Tombstones keep the chain forever**, and `forget` exists for lost streams only.

An opening namespace also reserves room for a terminal split.
When ordinary claims reach that limit, a new open orders a split and proceeds in the child that owns its key.
The split binds both child placements and the exact latest radix root in one certified source record.
After that record the source cannot select a new key.
A child validates absence against every inherited frozen root before deciding an opening.
Existing selection and stream identities survive the split, including claims a previous opener committed without creating the stream.
The frozen ancestors remain readable for opening witnesses.
