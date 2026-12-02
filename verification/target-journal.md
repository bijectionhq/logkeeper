# The writer-driven journal

2026-11-30. This is the specification of Logkeeper as built on `main`. It is the design of
[`writer-driven-endgame.md`](writer-driven-endgame.md), with the changes that landed folded
in, and it absorbs the notes on automatic repair and authenticated history that preceded
that design. The code is the authority where the two differ, and section 18 lists the
differences. The design record keeps the reasoning of the plan, the implementation waves and
the deletion order.

**Hard cutover.** Logkeeper was never deployed in production. Use fresh keeper storage
for a coordinated install. Record formats, wire messages, the WAL, checkpoints, the
ledger and archives use the current format. File magics identify the accepted formats.

The journal comes from these inputs:
- four independent designs of the ideal system, and three second-pass deep dives (fresh-read
  confirmation, holds versus grace, the granularity of agreement);
- Study 118 (`verification/118-holds-vs-grace`) and the RTDB ideal-design study;
- the RTDB spec `dev/doc/rtdb-multi-writer-driven.md` (requirements A1–A8 and H1–H9).

A **journal** is a set of **streams** over a roster of keepers. A stream is a totally
ordered, durable, fenced sequence of opaque **records**. The journal knows nothing about its
consumer: no checkpoints, object names, keys, holds, leases, workers, tenants or principals
beyond authenticated identities.

| Section | Topic |
| --- | --- |
| 1–2 | Decisions, trust model and terms |
| 3 | Entries: links take no LSN |
| 4 | Chained authority: anchor, stream IDs, signatures, proofs, the no-fork theorem |
| 5 | Writer-driven reconfiguration and the repairer |
| 6 | Batch append and timed originals |
| 7 | The keeper protocol (wire tables, writer and transport) |
| 8–9 | Storage, and the loss of more than a quorum |
| 10 | The contract, `journal-history` and `Writer` |
| 11 | RTDB alignment and what the consumer owns |
| 12 | Operations: configuration, CLI, metrics, CI, deployment |
| 13–14 | Test harness and names |
| 15 | Keeper storage and qualification |
| 16 | Verification |
| 17 | Owner decisions |
| 18 | Where the build differs from the design |

---

## 1. Decisions in one page

1. **Authority is a chain of signed links, outside the LSN space.**
   - Every stream has a **chain**. Its links are `Genesis`, `Seal` (writer epochs),
     `Reconfigure` (ensemble and key changes) and `Delete` (tombstone).
   - A link is an **entry** in the keeper log, beside batches of records, but it takes
     no LSN. `append(at)`, `head`, `read` and `trim` count consumer records only (A1).
   - Links are accepted, ranked, recovered and committed by the protocol that commits
     records, so they need no second agreement protocol.
2. **One trust anchor per journal.** The anchor is the genesis of the journal's own
   chain: the `JournalId` plus the first journal ensemble's keys.
   - The **journal chain** records the journal ensemble, keeper enrollments, key
     rotations and retirements.
   - **Stream IDs are content-addressed.** `create` returns
     `StreamId = H(genesis)`, where the genesis binds the `JournalId`, the creator's
     writer identity, a fresh random nonce and the first ensemble. Uniqueness comes from
     collision resistance, with no second agreement protocol.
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
  authenticated, authorized clients that follow the protocol.
- An attacker may steal private keys, but steals fewer than a majority of the keys
  of any ensemble that governs a link or a head. That bound includes keys
  taken after the keeper has left that ensemble.
- A keeper zeroes a private key once no chain on it names that key (section 4.10).
- Signatures therefore make every proof unforgeable by anyone holding fewer keys,
  including an attacker who tampers with archives, transport or storage.
- Full BFT against a keeper that lies in the protocol is out of scope.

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

- **Ranking at seal:** the highest `(synced, tail, chain_tail)` wins.
- **Publication** carries `head` and `chain_head` together, as one cut of the entry
  sequence. A keeper refuses a publication in which a link with `at < head` lies above
  `chain_head`, or in which the link at `chain_head` has `at > head`.
- **A record's epoch comes from the chain.**
  - Records after `Seal(e).at`, up to the next `Seal.at`, are epoch `e`'s.
  - Adopted records keep their own epoch and all lie at or below the adopting
    `Seal.at` (section 4.3).
  - The wire carries no epoch runs: a keeper derives them from its chain.
- **Trim** discards records only. Links and leaves are never trimmed.

### 3.2 Consumer arithmetic

| Call | Rule |
| --- | --- |
| `append` | Takes `at`. Requires `at == head + 1`, where `head` counts records only. |
| `head` and `seal` | Return record LSNs. |
| `read` | Returns records only. A `Page` has no typed entries. |
| `trim` | Takes a record LSN. |

RTDB's `checkpoint.through == floor - 1`, its "the head record is the state" rule and
its timed originals at `companion + 1` hold as they are.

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
  Writers and verifiers take keys and zones from it. No request describes the roster
  and no configuration lists keys or zones.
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
  6 Close        body = proposal: u128 ‖ identity_len: u16 ‖ identity ‖ floor: u64
```

The fields cover these facts:
- **Genesis** binds the journal, the creator, a nonce, the roster link its keys come
  from, and the first ensemble. Its digest is the stream ID.
- **Seal** binds the epoch to the writer's authenticated identity and proposal ID. Its
  `at` is the adopted tail, so later records are that epoch's.
- **Reconfigure** binds one slot change and the joiner's admission. A key rotation is a
  `Reconfigure` that keeps the keeper and changes its key.
- **Close** seals a data stream at its permanent record head and binds its retained floor.
  The keeper accepts it in the chosen history's Sync, then signs it once publication commits the cut.
  Once accepted, it prevents record extension and further floor advancement while it remains in that keeper's chain.
  Recovery may supersede an uncommitted close under the ordinary seal rules.
  Recovery, repair and deletion after a committed close use the same head, and the retained records and proofs remain readable until deletion.
- **Delete** is terminal. Its `at` is the final size.

A `Leaf` is `{ stream, at, writer_epoch, payload_sha256, timing }`, domain
`logkeeper/leaf\0`. Every keeper holding a committed record derives the same leaf from
the record, its epoch and, for a timed original, its retained evidence. Only timed
leaves carry time.

### 4.4 Signatures: one per keeper WAL round, delivered with the acknowledgement

A keeper signs only **committed** facts. Each one is a **statement**:

| Statement | Bytes | When it enters a round |
| --- | --- | --- |
| Head | `"logkeeper/head\0" ‖ stream ‖ size ‖ root ‖ link ‖ digest(link)` | The keeper's committed `(head, chain_head)` changed in this round. `root` is over its leaves `1..=head`. |
| Link | `"logkeeper/link-commit\0" ‖ digest(n)` | Link `n` committed in this round, and this keeper is in the ensemble before `n`. |
| Admission | `"logkeeper/admission\0" ‖ previous ‖ Member` | This learner has completed catch-up (section 5.3). |
| Timed sample | `stream::timed` statements | Signed with the member's `attestation` key, outside the round. |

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

**Why sign the committed head, not the accepted tail.** A design that signs each
keeper's acceptance over `(stream, size, root, ensemble)` is worse, for two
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
   ensemble at `chain_head`. An opt-in proof read can obtain the same statement after
   the preceding WAL round is durable. It signs from the local published root even
   when the writer did not deliver a complete certificate.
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
- There is no recertification. Old heads stay valid after rotation, because their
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

A checkpoint signed by its ensemble would verify with keys that come from the
checkpoint itself, so a signature adds no trust.
Mid-chain trust comes only from having verified the prefix, or from pinning, which is
why this design uses pinned checkpoints (section 17, D4).

### 4.10 Key rotation and revocation

**Key hygiene.** A keeper's history key is a dedicated Ed25519 key, never its TLS key
and never its timed-original attestation key. TLS keys sign handshake transcripts, rotate
with certificate renewal and may live in a terminator, whereas history signatures must
outlive certificates and must never be producible by a TLS oracle. A keeper refuses a
history key equal to either of the other two. The deployment launcher mints the history key
on first boot, beside the journal, so a lost disk is a new keeper with a new key.

| Operation | How |
| --- | --- |
| Rotate a key | `logkeeper journal enroll` re-enrolls the keeper with its new key, which becomes the keeper's newest `history.keys` entry. Writers, and the repairer for idle streams, see a member key that differs from the roster and append a per-stream `Reconfigure` that changes the key. Its admission is signed with the new key, and the outgoing ensemble certifies it, the rotating keeper signing with its old key. Once no chain on the keeper names the old key, the keeper's metrics report it unreferenced. The operator then removes it from config, and the keeper zeroes it. |
| Revoke a key or retire a keeper | `logkeeper journal retire` appends `Retire`. Writers and the repairer replace the member everywhere (section 5). Heads the key signed earlier stay valid. Lemma 5's bound stops it from certifying anything after its removal. |
| Rotate an attestation key | The same, through `Member.attestation`. |
| Change the journal ensemble | `Reconfigure` links in the journal stream. |

### 4.11 What a consumer configures

One opaque anchor file (`journalTrustAnchor`). Every proof verifies against
`(anchor, StreamId)`.

A consumer needs no key list, no trust file for timed originals and no per-stream probe.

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

No request replaces a member and no separate step seeds the spare.

### 5.2 Detection

A member is replaced when any of these holds:
- its lane has been unresponsive for `lane_timeout` (default 5 s). Reconfiguration costs
  no fence and no downtime, and every second spent at two copies is risk;
- it answers `NotFound` for a stream whose chain names it. A wiped keeper must take a new
  identity, and a keeper that lost the stream to a damaged WAL frame refuses it for good
  (section 15.2), so this counts as loss;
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

Keeper contiguity keeps it current from then on. No window exists in which the move has
happened and the spare is unseeded, because the copy completes before the move.

| Event | Outcome |
| --- | --- |
| Writer crash before the link | No change. `d` is an orphan learner (section 5.7). |
| Writer crash after some keepers accepted the link | An uncommitted entry. The next seal adopts it if the winning history holds it, otherwise a higher `Sync` supersedes it. `d` is not needed either way. |
| `d` lost before its admission | The barrier lifts and the next spare is tried. |
| `d` lost after its admission | The link still commits on `a` and `b`. The writer then replaces `d`. There are always at least two copies. |
| A second member of the governing ensemble lost | The stream is lost (section 9). |

### 5.4 In-flight appends and the Fenced invariant

A trim and a replica change take turns under the same placement lock.
A trim waits for an in-progress change before choosing its quorum.
A change started after a trim copies the advanced floor and bookmark into its learner before admission.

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
- an unanswered send may hold the record, so such an append is `Unavailable`;
- anything a successor may adopt reports `Unavailable`.

A writer gives up its epoch when its own link can no longer settle because a majority of an ensemble around the link refused it, one of them with a fence.
The records after the link wait for it, and the lanes that hold them have nothing more to send, so no reply would ever decide them at this epoch.
Every pending append reports `Unavailable`, since the next seal adopts or supersedes it.
A later append finds no open epoch and reports the fence the ensemble's promises show.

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
- **A2.** A `read` from a keeper that cannot supply `from` falls back to the next keeper,
  without waiting, whenever `from` is at or below a head the client already observed.

### 5.6 The repair daemon

`logkeeper repair --config FILE [--lost UUID]` handles only what a writer cannot: streams
with no live writer, including the journal stream.
It also restores the damaged records keepers list (step 7).

1. Probe the roster. A keeper is lost after `lane_timeout_secs` (default 5) or at once
   with `--lost`.
2. Send `List { member: lost }` to every reachable keeper.
   Each keeper pages an ordered reverse index of its committed ensemble and every locally accepted reconfiguration above the committed chain head.
   Accepting a reconfiguration can add members to discovery, and publication or replacement by a higher seal retires obsolete entries.
   This keeps both possible configurations discoverable when a writer stops between acceptance and publication.
   The index is rebuilt from the same WAL-backed chains used to maintain it.
   A listed configuration is a candidate. The repairer verifies the stream's authority before changing membership or discarding a copy.
   Listing pages run concurrently within the repair concurrency limit.
   A failed or invalid page marks discovery incomplete for that keeper, while the pass can still repair the streams it found.
   The one-shot command reports incomplete discovery as failure.
3. Skip a stream unless a majority of its governing ensemble answers `Check` with `idle_ms ≥ idle_after_secs × 1000` (default 60 s), and no keeper that answers reports less.
   A keeper that does not answer, including the lost one, is no evidence that the writer is gone, and the repairer's own view never is.
   `idle_ms` is a `StreamView` field: the time since the keeper last accepted a proposer's mutation of the stream.
   Reads, `Create`, `Discard` and a `Join` to an existing copy do not count, and a keeper restart resets it.
4. Seal at `max(promised) + 1` with the repairer identity, using the same `Writer`, then
   call `Writer::reconfigure`. The `Seal` link records the repairer's tenure.
5. Report each stream as `Reconfigured`, `Degraded` (no spare), `Lost`, or `Active` (step 3 skipped it).
6. Send `Discard` to orphan learners and departed copies.
7. Restore damaged records, independently of lost keepers.
   On every probe the daemon pages `Damaged` from each reachable keeper.
   For each listed record it fetches the record's leaf with an inclusion proof under a certified head and verifies it against the anchor, then reads the record from another member of the stream's verified ensemble with `Read`.
   It sends the first copy whose SHA-256 equals the leaf's payload digest to the damaged keeper with `Restore`.
   A timed original is left listed: `Read` serves its payload without the evidence its leaf covers.

Run one repairer. Two are safe but can fence each other's passes.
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
  boundaries.
- **One leaf per record.** RTDB proves individual records.
- **Signatures.** One per keeper WAL round, over committed statements (section 4.4).
  None per record, batch or request.
- The hot path stays one accept round plus one publication round.

A fresh observer pins a tail sampled from a quorum and waits for a quorum to publish
through it. If the writer disappears after the quorum accepted a record but before
publication, the observer returns `Unavailable` until a new seal adopts and publishes
the accepted prefix. A lost publication reply differs: if the quorum durably published
the head, an observer can already see it. Both histories are exercised by
`fresh_head_requires_publication_after_quorum_acceptance_and_writer_loss` against the
writer and keeper transport.

Moving the acknowledgement to acceptance under this read protocol would leave that
first history unresolved until takeover, even when a quorum can still answer checks.
A shorter write path therefore needs a read protocol that can safely resolve accepted
tails and preserve the acknowledged frontier after writer loss. Measure write and fresh
read latency together with the `stream-measure` `commit` and `head` workloads.
Both accept `healthy`, `missing`, or `slow:ADDED_RTT_US` after their workload arguments.
`missing` stops one keeper after the streams are ready. `slow` adds the given round-trip
delay to that keeper. Each result reports the chosen condition, per-keeper delay, request
counts, and latency percentiles. The `head` workload reports writer and observer results
with and without concurrent appends.

### 6.3 Timed originals (A4)

- `Writer::timed_original_capacity(stream)` checks the verified stream chain and
  current roster. The two staging members must have enrolled attestation keys
  installed in that stream, and both must confirm the settled chain tip under
  the same synced writer. This check describes the placement's capacity. Timed
  append verifies the exact receiver certificate and live clock evidence.
- `Writer::append_timed_original(original, payload) -> Inclusion` runs under the calling
  writer's sealed epoch. No session is involved.
- `Writer::prove_timed_original(original) -> Inclusion` works from any reader, including after the writer has been replaced, and verifies under the anchor.
  The verified leaf binds the requested stream, position, writer epoch, payload digest, cutoff and receiver certificate.
- A timed original is its own entry, `Timed { evidence, payload }`. It is never part of a
  batch, because its evidence binds one payload, one position and one cutoff.
- The writer reserves the position. Typically that position is `companion + 1`,
  and the companion is an ordinary append.
- The two staging members are named in the evidence. Both must belong to the governing
  ensemble. They are its first two members, so a keeper derives them from its own chain.
- Keepers verify samples against the staging members' `attestation` keys taken from
  their own chain. A keeper signs its own sample only under the attestation key its chain
  names for it, and its configured `clock` mount supplies that key.
- A staged original never becomes visible without timely evidence.
- The leaf's `timing` carries `exclusive_cutoff_micros`, `receiver_certificate_sha256`,
  `quorum_sync_upper_micros` and `evidence_sha256`. Its inclusion under a cut is the
  proof.
- A `Reconfigure` barrier waits until no timed reservation is outstanding. A reservation
  whose staging member is lost fails `Unavailable` under the existing supersession
  rules.

### 6.4 Quorum clock samples

A consumer's writer can judge its own clock against the keepers' instead of trusting one machine's.
- `Writer::sample_clock(stream) -> QuorumClock` sends one fresh 32-byte challenge to every member of the stream's governing ensemble as `SampleClock`.
- A keeper answers only from its configured `clock` mount, and only for the stream its receiver certificate names.
  A shared keeper can resolve a receiver certificate from its protected mount by the application stream ID.
  The mounted certificate binds the exact stream, cell, engine image and receiver scope, and must verify against the configured issuer.
  The keeper checks the current certificate and its exact digest before sampling a timed original.
  The mount reads the private clock service under its own challenge domain and returns `lower = sample - error` and `upper = sample + error`, so the keeper's true time lies within them at some instant while it handled the request.
- The keeper signs `logkeeper/stream/clock-sample\0 || stream || keeper || challenge || lower || upper` under the attestation key its chain names for it in the governing ensemble.
  It writes nothing, observes the state after preceding WAL writes are durable, and is never part of an envelope.
- The writer keeps each bound whose signature verifies under the attestation key its verified chain names for that member.
  `QuorumClock` holds bounds from distinct ensemble members, at least a majority of them, and reports that majority as `quorum()`; otherwise `sample_clock` fails `Unavailable`.
- Logkeeper does not judge the consumer's clock.
  The consumer reads its own clock before and after the call and requires a `quorum()` of bounds to agree with it, so one drifting keeper can neither admit a skewed consumer clock nor refuse a correct one.
- Keepers without a `clock` mount refuse `SampleClock` as `Unauthorized`, and a writer then sees `Unavailable`.

---

## 7. Keeper protocol

The wire is one protobuf schema (`src/stream/codec.rs`). Each frame is a big-endian `u32`
length and a protobuf request or reply, at most 64 MiB. All successful mutations are
durable before their replies. `Check`, `Read`, `Recover`, `List`, `Damaged` and the proof reads only observe
state. `Check` and the proof reads need client authorization, every other request writer
authorization. The tables list every variant of `Request`, `Reply` and `Refusal` in
`src/stream/wire.rs`; `verification/check_journal_wire.py` fails when a row and a variant
disagree.

A stream's **ensemble** is its three members, normally one per zone. The writer drives the
protocol and keepers never coordinate with each other on the hot path. The authenticated
transport supplies the caller `Identity`, and no mutating message carries a claimed one.
One proposer drives a given epoch. A writer instance generates a proposal ID and shares it
across its handles. A takeover elects a fresh epoch, and a reconnect at the same epoch
retries the existing proposal. The keeper stores and echoes the proposal ID with the
promise.

A keeper's **tail** and **chain tail** are its last accepted record LSN and link index,
which can include uncommitted entries. Its **head** and **chain head** are the last it
knows to be committed. `StreamView` is
`{ promised, synced: Option<Epoch>, tail, head, floor, chain_tail, chain_head, certified: Option<Certificate>, ledger_complete: bool, idle_ms: u64 }`.
The promise is `promised: Option<(Epoch, Identity, u128)>`: the epoch, the authenticated
identity and the proposal ID. `idle_ms` is the time since the keeper last accepted a
proposer's mutation of the stream (section 5.6). The keeper also persists its tombstone.

### Requests

| Request | Keeper rule |
| --- | --- |
| `Create { genesis: Genesis, roster: Vec<CertifiedLink> }` | This keeper is a genesis member, and the keys match its enrolled keys. Derives the ID and persists `[genesis]` with the signed journal prefix through the genesis's roster link. Idempotent. Refused for a tombstoned or departed copy. |
| `Join { stream: StreamId, authority: Authority }` | Verifies the genesis digest against the stream ID and each stream link certificate from that genesis. A reader checks the roster against its own anchor. Persists a learner with the genesis, roster prefix and stream chain. Replies `Joined` or `Stale { links }`. |
| `Seal { stream: StreamId, epoch: Epoch, proposal: u128, chain_head: LinkIndex, certified: Option<Certified> }` | Promise `epoch` to this proposer, which needs a higher epoch, or the same epoch, identity and proposal ID, and policy approval. Refuses `Stale { links }` when a link this keeper committed after `chain_head` is a `Reconfigure` (section 5.5). Learners accept. `certified` is stored, not verified. |
| `Prepare { stream: StreamId, epoch: Epoch, proposal: u128, chain_head: LinkIndex, certified: Option<Certified> }` | Promise a managed recovery ballot. Sync publishes a `Stabilize` link while retaining the logical grant. A keeper holding a managed stream refuses the legacy `Seal` request. |
| `Sync { stream: StreamId, epoch: Epoch, floor: Lsn, bookmark: Option<Lsn>, replay: Option<ReplayBookmark>, from: Lsn, entries: Vec<Entry>, leaves: Vec<Leaf>, head: Lsn, chain_head: LinkIndex, complete: bool, certified: Option<Certified> }` | Installs a range of the chosen history over entries, and its leaves. A floor installation records `bookmark` with the floor, and `replay` carries the chosen history's replay bookmark. Its links are the chosen history's from an index at or below the keeper's `chain_head + 1`; links before the first record may sit below `from`. The keeper keeps its committed links, checks that any it repeats are identical, and replaces its uncommitted ones; a Sync with no link drops them. A record takes the logical writer generation that governs its position. Legacy records derive it from `Seal`; managed records derive it from ordered grants. `leaves` fills the ledger from its first missing leaf and installs once the root over them and the keeper's own records equals the stored certified head's; leaves are not written to the WAL. Staged data and a floor change nothing visible until the complete Sync installs the history, sets `synced` and publishes `head`. A synced keeper accepts only a floor installation or an identical complete retry. A learner's complete reply includes its admission share. |
| `Append { stream: StreamId, epoch: Epoch, at: Lsn, entries: Vec<Entry>, head: Lsn, chain_head: LinkIndex, certified: Option<Certified> }` | Requires the promise and `synced`. A synced learner accepts, and the proposer decides what counts. Extends at `tail + 1` or verifies the whole retry range, and applies the link rules of section 4.5. An empty append can publish `head` (and `chain_head`) without adding an entry. The published cut must fit the resulting tail and chain. The publication that commits a `Delete` is answered after the stream's files are durably retired. |
| `Trim { stream: StreamId, epoch: Epoch, through: Lsn, bookmark: Option<Lsn> }` | Requires the promise and `synced`. Discards records through `through`, at or below the local head, and records `bookmark` with the raised floor. Links and leaves are never trimmed. |
| `MarkReplay { stream: StreamId, epoch: Epoch, through: Lsn, at: Lsn }` | Requires the promise and `synced`. Records the published record at `at` as a replay checkpoint covering records through `through`, without moving the floor. It requires a nonzero floor, `through` at or above `floor - 1` and below `at`, and `at` at or below the head. A bookmark no newer than the current one changes nothing. Returns the durable view. |
| `Check { stream: StreamId, epoch: Epoch }` | Returns the durable view. Observes only. The caller uses the requested epoch to identify eligible replies. |
| `HeadShare { stream: StreamId }` | Opt-in proof read. Signs the locally published head under its governing member key from the complete local root. It writes no journal state. |
| `FinishPublication { stream: StreamId, epoch: Epoch, proposal: u128, published: Certificate, records: Vec<Bytes> }` | A recovery writer forwards the single share returned directly by a live, distinct voter for its published cut. Requires the same settled link and an exact root over the local prefix and any missing ordinary records. Advances the record head using ordinary publication and returns `Appended`, or `Checked` when the cut is already covered. |
| `Recover { stream: StreamId, epoch: Epoch, from: Lsn, max: u32 }` | Requires the promise. Returns entries: the records from `from` and the links after record `from - 1`, including entries above the local head, with no wait. A page that stops before the tail leaves the links after its last record to the next page. |
| `Read { stream: StreamId, from: Lsn, max: u32, wait_ms: u32 }` | Retained committed records up to the local head (or, above it, up to the stored certified head when the keeper's own records match its root). A page can stop early at the wire byte limit. When the start is past the head and `max` is positive, waits up to `wait_ms`. |
| `Chain { stream: StreamId, from: LinkIndex }` | Proof read, served by any holder, including a lone survivor. Links carry every share the keeper holds, its own included. |
| `Leaves { stream: StreamId, from: Lsn, max: u32 }` | Proof read. Committed leaves from `from`. |
| `Path { stream: StreamId, at: Lsn, size: Lsn }` | Proof read. The leaf at `at` and its inclusion path in the tree of `size`. |
| `Consistency { stream: StreamId, earlier: Lsn, later: Lsn }` | Proof read. The root at `earlier` and the consistency path to `later`. |
| `SampleClock { stream: StreamId, challenge: [u8; 32] }` | Section 6.4. Signs a bound on this keeper's true time for the challenge, from its `clock` mount, under the attestation key its chain names for it. Writes no state and is refused in an envelope. |
| `StageOriginal { stream: StreamId, original: TimedOriginal, payload: Bytes }` | Writes exact original bytes to the protected staging area of one of the two staging members its evidence names, and signs a timed sample under the attestation key the chain names. |
| `List { cursor: StreamId, member: KeeperId, max: u32 }` | Observes only. Lists in stream order, after the exclusive `cursor`, the copies whose chain names `member`, learners and departed copies included (flagged). |
| `Enrollment` | Answered by the node, not a stream, for any authorized client: the keeper's newest history key, attestation key and zone, and its share over `Statement::Admission { previous: [0; 32], member }`, which proves it holds that key. `journal init` builds the anchor from it, and `journal enroll` the `Enroll` link. |
| `Discard { stream: StreamId, authority: Authority }` | Section 5.7. Drops a copy that `authority` shows this keeper no longer serves. |
| `Damaged { cursor: StreamId, max: u32 }` | Observes only. Lists in stream order, after the exclusive `cursor`, at most `min(max, 256)` live streams with committed records the keeper found damaged and has not restored, each with at most 1,024 positions (section 15). |
| `Restore { stream: StreamId, at: Lsn, record: Bytes }` | Replaces the stored bytes of the retained committed record at `at` (`floor ≤ at ≤ head`) with `record`, its stored form, only when the leaf derived from `record` with the retained record's epoch and kind equals the leaf the keeper's ledger holds for `at` (section 15). A record already intact in its pack is answered at once; otherwise the reply follows the checkpoint that packs `record`. Anything else is refused and changes nothing: `NotFound`, `Deleted`, `Departed`, `AboveHead` above the head, `BelowFloor` below the floor, `Gap` without a stored leaf and `Conflict` for a different leaf. |
| `Envelope(Vec<Request>)` | A node-level envelope of independent single-stream requests from one client process. Each is authorized and decided separately, in arrival order, in one durable WAL round, and keeps its own rule, refusal and fence. Never empty or nested. |

### Replies

| Reply | Meaning |
| --- | --- |
| `Created` | The stream exists. |
| `Joined` | The learner copy is stored. |
| `Sealed { view: StreamView, shares: Vec<Certificate> }` | The promise is durable. `view` describes the keeper's history; `shares` are this keeper's shares of the statements its deciding round signed for the stream, each as a one-share certificate with its statement. |
| `Synced { tail: Lsn, shares: Vec<Certificate>, admission: Option<Share> }` | The keeper staged or installed the range. `tail` is the view's tail. `admission` is a learner's admission share once its ledger is complete and its tail equals the assigned tail. |
| `Appended { tail: Lsn, chain_tail: LinkIndex, shares: Vec<Certificate>, admission: Option<Share> }` | The keeper accepted the entries or already held them. `tail` and `chain_tail` are the view's. `shares` and `admission` as for `Synced`. |
| `Trimmed { floor: Lsn, bookmark: Option<Lsn> }` | The floor advanced through the requested position, with the bookmark recorded for it. |
| `Checked(StreamView)` | The keeper's durable view. |
| `HeadShare(Certificate)` | One share of a statement about this keeper's locally published head. |
| `Records { floor: Lsn, records: Vec<(Lsn, Bytes)>, head: Lsn }` | One keeper's retained slice. For `Read`, every position is at or below the served head. |
| `Entries { floor: Lsn, entries: Vec<Entry>, head: Lsn }` | The accepted entries answering `Recover`, from its `from`. Can reach the tail. |
| `Chain { genesis: Genesis, links: Vec<CertifiedLink>, roster: Vec<CertifiedLink> }` | The genesis, the stream links after `from`, and the journal prefix through the genesis's roster link. For the journal stream itself, its links are in `links` and `roster` is empty. |
| `Leaves { leaves: Vec<Leaf> }` | Committed leaves. |
| `Path { leaf: Leaf, path: Vec<Digest> }` | A leaf and its inclusion path. |
| `Consistency { root: Digest, path: Vec<Digest> }` | The root of the earlier tree and the path to the later one. |
| `OriginalSample(TimedSample)` | The timed sample for a staged original. |
| `ClockSample(ClockSample)` | A signed bound on the keeper's true time for a `SampleClock` challenge. |
| `Listed { streams: Vec<(StreamId, [KeeperId; 3])> }` | Matching streams with their ensembles. Fewer than `max` entries ends the listing. |
| `Discarded` | The copy is dropped; its chain is kept. |
| `Damaged { streams: Vec<(StreamId, Vec<Lsn>)> }` | Streams with damaged committed records, each with its damaged positions in ascending order. Fewer than `max` streams ends the listing. |
| `Restored` | The record holds the restored bytes durably. |
| `Enrollment { enrolled: journal_history::Enrolled, admission: Share }` | The answer to `Enrollment`. |
| `Refused(Refusal)` | The keeper refused the request. |
| `Envelope(Vec<Reply>)` | One reply per request of an `Envelope`, in request order. |

### Refusals

| Refusal | Meaning |
| --- | --- |
| `Fenced { promised: Epoch }` | The request lacks the current epoch, identity and proposal promise. |
| `NotSynced` | The requested epoch has not synced. |
| `Gap { head: Lsn }` | The requested range would leave a gap. |
| `Conflict { head: Lsn }` | The requested range conflicts with the keeper's history. |
| `BelowFloor { floor: Lsn }` | The start is below the keeper's floor. |
| `AboveHead { head: Lsn }` | A requested bound exceeds the keeper's head or would publish beyond its resulting tail. |
| `Full { floor: Lsn }` | The stream has exhausted its quota. `Trim` needs no space. |
| `TooLarge { max: u32 }` | A record exceeds the configured record size limit. |
| `NotFound` | The stream is absent. |
| `Deleted` | The stream has a tombstone. |
| `Unauthorized` | The request failed authorization, policy or chain validation. |
| `Stale { links: Vec<CertifiedLink> }` | This keeper's committed chain is newer: its certified links after the caller's follow (section 5.5). |
| `Departed` | This keeper no longer serves the stream, except chain reads. |
| `Busy` | The keeper has exhausted its ordinary `Read` or `Recover` payload budget. The caller can retry or use another keeper when its protocol allows. |

`certified` in `Seal`, `Sync` and `Append` is the newest certified head and the link
certificates a writer piggybacks (`Certified { head: Certificate, links: Vec<CertifiedLink> }`).
Keepers store it without verifying it.

A `Sync` or `Append` that targets a `Delete`d, departed or absent stream is refused with
the matching refusal. The `Delete` link is committed through `Append`: there is no
delete request.

### Writer and transport

- **Seal.** From a majority's durable promises, choose the history with the highest
  `(synced, tail, chain_tail)`. Fetch accepted entries with `Recover` and install that
  history, links included, with a complete `Sync` on a quorum of every ensemble that a
  link in it names. Install the seal's own `Seal` link, and publish the adopted cut to a
  quorum before returning the head. Retry the selected history at the same epoch after an
  uncertain result.
- **Append.** Pipeline independent keeper lanes. Each lane sends the contiguous run of
  known entries from its tail in one `Append`, so concurrent appends to one stream share a
  keeper round. The writer keeps committed payloads, within a byte bound, until every lane
  has accepted them. A keeper checks capacity for a new append, and an identical retained
  retry bypasses the check. The writer can discard its pending suffix after current
  capacity refusals at its first position from every lane, provided no unanswered append
  can still reach that position. A capacity failure without a definitive refusal returns
  `Unavailable`. After an uncertain result a lane resends one record and adopts the
  keeper's tail up to the highest position the writer has assigned. Two durable
  acceptances at the writer's epoch choose the entry. Publish the cut to a quorum before
  acknowledging the append. An isolated append takes an accept round followed by a
  publication round. If the first accept could advance the head, one keeper could serve the
  record while the other two fence that writer and adopt a history without it. If the
  writer instead acknowledged on acceptance alone, a fresh read index could sample the
  acknowledged tail while every eligible head remained behind it. A fence or any other
  publication failure after choice returns `Unavailable`.
- **Head.** Open a fresh `Check` round after the invocation and batch callers waiting when
  it opens. A writer can use append replies from requests sent after the round opened. It
  covers the sampled tails with a chosen head and confirms publication. An observer's read
  index is the maximum tail of an eligible quorum at the same promise and synced epoch,
  from its first complete round. It requires quorum head coverage for that position and
  returns it. Later rounds wait for coverage of the same index and do not resample it, so
  continuing appends cannot starve the call. The freshness and quorum rules use no leases.
- **Published recovery index.** Writer recovery can sample published heads on the same eligible
  quorum and require quorum coverage of their maximum. This index covers every append acknowledged
  before the call. The successor checks its application's lease at this cut, then seals to recover
  the accepted suffix before admitting writes.
  A recovery writer can repair split publication under an unchanged proposal and
  settled membership. It obtains a head share directly from the live publishing
  keeper, then asks a different voter in the same ensemble to advance its head only
  if its exact prefix extends to that root.
  The caller can supply ordinary records the target lacks, taken directly from
  the publishing voter's retained data.
  The target checks the full root before incorporating those records in its WAL.
  The request is admitted on a writer-authorized connection. A networked
  receiver independently retrieves the exact published statement from the
  named keeper over authenticated peer TLS, then rechecks the proposal, link
  digest and local prefix before using the standard durable publication transition.
  Only a target that advertises support in its view receives this request.
  A fresh quorum observation still determines the returned recovery cut.
  This path covers up to one ledger ingest window and one page of record bytes.
  A historical published cut can be read across mismatched current promises
  when two live governing voters hold the same complete published prefix and
  matching retention metadata. The caller verifies both signatures over the
  same head and governing link. The returned maximum promise is a ballot
  hint. The cut carries evidence of historical publication for replay, and
  conveys no linearizable-head, lease, or writer authority.
  Repair of a copied timed original requires the original durable timing evidence
  and remains a responsibility of ordinary seal recovery.
- **Read.** Try the nearest keeper first. Each successful page comes from one keeper, with
  the first reply's head bounding any later chunk. Fall back to the next keeper, without
  waiting, if the keeper cannot supply the requested records. TCP discovery ranks the
  routes by connection time, independently of ensemble order. Explicit routes use their
  supplied order.
- **Reconfiguration.** Section 5.
- **Transport.** `Transport::identity()` is the authenticated caller, `read_order(ensemble)`
  supplies member preference, and `call(keeper, request)` returns a reply or a
  `TransportError` (`Unreachable`, `TimedOut` or `Protocol(String)`). A capacity refusal
  ends delivery of that call. TLS 1.3 with client certificates uses ALPN
  `logkeeper-stream-v3`. A process shares one long-lived connection per keeper among all
  its streams. Requests queued while a frame is written are coalesced into one `Envelope`,
  up to 4 MiB, and frames are pipelined. The keeper decides a connection's frames
  concurrently and answers them in frame order. Waiting reads, deletes and requests of
  1 MiB or more use separate pooled connections, so they never delay the shared
  connection's replies.
- **Journal URL.** `logkeeper+tls://ENTRY,ENTRY,...` with three or more entries. An entry is
  `UUID@HOST:PORT`, which connects lazily and is checked against the certificate on first
  use. `journal init` can discover an unnamed `HOST:PORT` using the keeper's certificate
  and emits a named URL. A keeper's identity (`KeeperId`) is the UUID in the URI SAN
  `urn:logkeeper:keeper:UUID`. Spares appear in the URL like every other roster keeper;
  the roster itself comes from the journal chain.

---

## 8. Storage

- **WAL and checkpoint** carry entries. A link frame carries the link. The stream view
  persists `chain_tail`, `chain_head`, the newest certified head and the link
  certificates.
- **Ledger** (`DATA/history/<stream>.leaves`): CRC-framed leaves, always on. It is derived
  data beside the WAL, not part of the WAL or checkpoint formats, and holds committed
  leaves only, so no rollback is needed. Leaves are ingested after the round's WAL sync.
  A CRC-framed `<stream>.frontier` holds the size and Merkle peaks of a durable leaf prefix.
  The keeper syncs the leaves before replacing this file, at most 4,096 ordinary leaves
  after the previous frontier and before a `Trim` or `Sync` can discard covered records.
  First use reads that frontier and at most one batch after it. A torn tail is cut and
  recomputed from retained records.
  Sync pages stage in order, including before the completing Sync publishes its floor.
  The keeper checks their combined root with its retained records against the stored
  certified head, then streams the staged leaves into the ledger and publishes their
  durable frontier before signing admission. An interrupted installation without a
  published frontier leaves a gap that another Sync can fill. Departed and deleted
  streams remove the leaves and the frontier.
- **Chain**: the stream's genesis, its signed roster prefix and its own links live in its checkpoint row and in the WAL frames that installed them.
  Trim leaves these intact, so a lone survivor can supply every link needed to verify a proof against the anchor.
  A tombstone or departed copy keeps its row.
- **Timed stages** (`DATA/timed-original/<sequence>.batch`): a pack holds independently admitted origins and payloads, with each signed sync bound appended after the payload pack is durable.
  A completed bound is durable before the corresponding reply.
  A keeper processes unrelated streams while a timed pack waits for storage or clock samples.
  A stage holds its stream position until the application WAL records the timed effect or a superseding change.
  Recovery preserves each such reservation and returns only a retained, verified bound.
  A stage without a complete bound is never sampled again.
  The keeper removes retired packs and compacts partial packs while preserving their live reservations and original bounds.
  Stream erasure waits for reclamation of its retired stage payloads.
  Existing `LKSTAGED` stage files are read until their reservations retire.
- **Round signing** needs no storage. A round's signature is computed after its sync and
  before its replies.

---

## 9. Losing more than a quorum, and salvage (A8)

If two members of the ensemble governing the next entry are lost, the stream is **lost**.
- There is no operator recovery fence, no `Recovered` error, no recovery entry and no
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
| `salvage_read(&survivor, from, max) -> Page` | Reads records from the keeper in that discovery result, bounded by the result's cut. Verify the bytes against the archive. |
| `salvage_archive(&survivor) -> Archive` | Reads that keeper's leaves through the same cut. The archive verifies offline against the anchor. |

A cold quorum reader without a covering certificate asks for `HeadShare` replies.
It can archive the last publication after the writer exits by combining matching
shares and verifying the resulting certificate against the stream's certified
authority. A lone survivor still serves salvage through a stored complete certificate.

**Salvage procedure.**
1. Choose the highest verified cut among the survivors.
2. Use that `Survivor` for the archive and every records page in `[F, end]`, where `F` is its floor. A newer certificate does not change the selected end.
3. Check each record's SHA-256 against its archive leaf.

RTDB's rules R1–R5 apply unchanged. No two survivors can hold different records at or
below a certified size (the theorem), so a mismatch is a fault.

RTDB restores into a successor stream. `create` always returns a fresh ID, so the
lost ID cannot be reused.

**Reclaiming the survivor.** `logkeeper keeper forget --config FILE --stream ID`
(offline) drops the survivor's records and leaves and keeps the chain, marked `lost`. An
operator uses it after RTDB has salvaged the stream.

---

## 10. APIs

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
- The signed writer's `close(stream)` returns the head of the quorum-certified Close link for a data stream.
  A retry, including from a fresh writer after a lost reply, returns that head.
  A later seal can maintain placement or delete the stream, and cannot grant permission to add records.
- `delete` commits a `Delete` link. A writer without an epoch first seals at
  `promised + 1`.
- `Corrupted` means served data failed verification.


**Semantics.** `StreamId(u128)` names a stream, `Epoch(u64)` is its writer fence and
`Lsn(u64)` is a record position. `Identity` is the caller's authenticated client
certificate URI SAN, and a handle carries it. The first record is at LSN 1. The **head**
is the last committed LSN, or 0 for an empty stream. The **floor** is the first retained
LSN. A `Page` holds `floor`, `records` and `head`, all from one keeper's view.

| Call | Semantics |
| --- | --- |
| `create(genesis)` | Creates the stream the genesis names and returns its ID, `H(genesis)`. Idempotent. A deleted ID cannot be recreated. |
| `seal(stream, epoch)` | Fences lower epochs and returns the head, which covers every earlier acknowledged append. An equal-epoch retry by the existing proposer is idempotent. A new proposer at the same epoch is fenced, including a restarted writer with the same identity. |
| `append(stream, epoch, at, records)` | Commits `records` at `at ..= at + n - 1` under the sealed epoch and identity, where `at == head + 1`. An identical retained retry returns the last LSN. A different record at a committed position returns `Conflict`. Section 6.1. |
| `read(stream, from, max, wait)` | Reads the contiguous committed slice in `[from, from + max)` through the serving keeper's head, waiting up to `wait` when `from` exceeds the observed head. Tries another keeper if the first cannot supply the records. Returns `Trimmed` only if the start is unavailable and below an observed floor. A page can lag `head()`, include records another keeper trimmed, or include retained records until the serving keeper observes a deletion. |
| `head(stream)` | Returns a head that existed during the call and covers every LSN acknowledged before the call began. |
| `trim(stream, epoch, through)` | Advances the floor to `through + 1` under the sealed epoch and identity. `through` cannot exceed the head. The floor never decreases. |
| `delete(stream)` | Commits a terminal `Delete` link. A keeper with the tombstone refuses everything except chain reads and an idempotent delete. |

| Error | Meaning |
| --- | --- |
| `Fenced { current }` | A higher epoch has sealed, or a different proposer sealed this epoch. |
| `Conflict { head }` | The position or payload conflicts with the journal, or the batch is empty. |
| `Trimmed { floor }` | A position below an observed floor is unavailable. |
| `TooLarge { max }` | A record or batch exceeds a limit; `max` is the limit exceeded. |
| `Full { floor }` | The stream's byte quota is exhausted. `trim` frees quota and needs no space. |
| `NotFound` | The stream does not exist at the responding authority. |
| `Deleted` | The stream was deleted. |
| `Unavailable` | Retry. A mutation's outcome may be unknown. |
| `Corrupted` | Served data failed verification. |

Committed records are contiguous and immutable. Seal covers acknowledged appends and
prevents lower epochs from committing new records. Head is linearizable. Append is
conditional and supports retained identical retries. The conformance history checker
compares a read's exact payloads and bounds with committed history, including prefixes
retained below another keeper's floor. Writes and head use quorum confirmation. An
acknowledged record has two durable copies in different zones, so the surviving copy
suffices after the loss of a zone.

An mTLS identity listed in a keeper's `clients` may read and check head. Only identities
listed in `writers` may create, seal, append, trim or delete. The optional `SealPolicy`
defaults to allow, and no policy ships. The consumer owns the takeover policy and applies
records through the head that `seal` returns before serving. A stream admits writes
through at most one authority across crashes, stale routes and reconfiguration.

RTDB owns checkpoints, holds, sessions and activation as records.

### 10.2 `journal-history` (crate `history/`)

The crate is pure. It does no I/O and depends only on `journal-contract`, `sha2` and
`ring`. It contains:
- the Merkle tree: a paged RFC 6962 tree, generic over the leaf;
- the archive framing;
- `Anchor`, `JournalId`, `KeeperId`, `Member`, `Ensemble`, `Roster`, `Link`,
  `LinkIndex`, `CertifiedLink`, `Chain`, `JournalChain`, `Statement`, `Share`,
  `Certificate`, `Signer`, `Authority`, `Checkpoint`, `TreeHead`, `Cut`, `Leaf`,
  `Timing`, `Inclusion`, `Consistency`, `Archive`, `Survivor`, `KeeperRef`,
  `Enrolled` and `ProofError`. `KeeperId` lives here, and `stream::wire` re-exports it;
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
    fn salvage_read<'a>(&'a self, survivor: &'a Survivor, from: Lsn, max: usize) -> BoxFuture<'a, Result<Page>>;
    fn salvage_archive<'a>(&'a self, survivor: &'a Survivor) -> BoxFuture<'a, Result<Archive>>;
}
```

The Merkle tree verifies each loaded stored page against its retained subtree root before returning leaves.
Every proof is verified before it is returned. RTDB's `JournalTrustAnchor`,
`AuthenticatedCut`, `HistoryInclusion` and `HistoryArchive` wrap `Anchor`, `Cut`,
`Inclusion` and `Archive`. `Anchor::{read, journal, independent_of}` and
`Cut::{verify, journal, stream, end, root, same_prefix}` match RTDB section 4.11,
except that the pure `Anchor::read` takes a reader and RTDB opens the path.

### Managed writer grants

An ordinary stream enters managed mode when a quorum publishes its first
`Stabilize` link. Upgrade every governing keeper and writer consumer, then
drain the legacy writer or wait for its lease to expire before opting the
stream in. The first stabilization inherits the final legacy
writer identity, proposer nonce and generation. Its application lease remains
in the legacy record history until an ordered grant sets a signed expiry.

`Prepare` persists a physical ballot. Recovery adopts the accepted prefix and
publishes a `Stabilize` link at its exact tail while preserving the logical
grant. A coordinator can finish that prefix without admission to originate
application records. The incumbent may establish a later ballot with its
original proposer nonce and continue under the same logical generation.
A managed keeper refuses legacy `Seal` for this stream.

`Grant` orders renew, release and acquire in the same chain as data and
membership. Its record position and predecessor bind the exact stabilized
cut. The voter also compares the retained floor and bookmark. The grant
binds the logical generation to the authenticated coordinator's identity and
proposal ID. Change requests use a stable operation ID to recover an unknown
outcome. A named release is consumed by its exact recipient and token. The
application checks placement, custody and the conservative clock bound
before it submits an acquisition or renewal. This protocol assumes
non-equivocating authenticated proposers, as does writer-driven recovery.

A commissioned roster binds two exact proposers, a funding commitment and an authenticated funding authority.
Only a proposer in the current roster can acquire the writer grant or consume a named release.
The incumbent can establish the first funded roster or repeat it.
The funding authority can replace both proposers after the incumbent's lease expires.
A replacement settles the accepted cut before clearing the expired holder and preserves the logical generation until acquisition.
The funding authority may pause writes at a settled cut while retaining the current grant and funding.
The pause disables acquisition, renewal and appends until the funding authority resumes the exact pause or the stream closes permanently.
The funding authority may replace an expired roster during its exact pause and advance its admission order while the replacement remains paused.
Install support for replacement on every keeper, proposer, and proof reader before the first replacement.
An exact replacement retry keeps its original elapsed sample and nonce.
Only the designated funding authority can permanently close a funded stream.
An administrative retry identifies its original command by the authenticated funding principal and operation ID across proposer restarts.
A pause or resume advances the admission order recorded by the stream.
A resume can advance that order before a pause arrives, so a delayed older pause cannot close admission again.

A timed original records its logical generation and retains the original
payload and signed evidence during recovery. The keeper persists the physical
ballot of an outstanding staging reservation separately from that original.

### 10.3 `Writer`

```rust
Writer::new(transport: Arc<dyn Transport>, keepers: impl IntoIterator<Item = KeeperId>, anchor: Anchor) -> Result<Writer>
impl Journal for Writer; impl History for Writer;
async fn Writer::genesis(&self) -> Result<Genesis>        // refreshes the verified journal chain; fresh nonce, placement from its roster
Writer::with_seal_policy(policy) -> Writer
Writer::confirm_writer_head(&self, stream: StreamId, epoch: Epoch) -> Result<Lsn>
Writer::observed_head(&self, stream: StreamId) -> Result<ObservedHead>
Writer::trim_with_bookmark(&self, stream: StreamId, epoch: Epoch, through: Lsn, bookmark: Lsn) -> Result<()>
Writer::with_timed_original(max_payload_bytes: usize) -> Writer
Writer::append_timed_original(&self, original: TimedOriginal, payload: Bytes) -> Result<Inclusion>
Writer::prove_timed_original(&self, original: TimedOriginal) -> Result<Inclusion>
Writer::sample_clock(&self, stream: StreamId) -> Result<QuorumClock>  // section 6.4
Writer::with_lane_timeout(Duration) -> Writer
Writer::with_certify_interval(Duration) -> Writer
Writer::reconfigure(&self, stream: StreamId, slot: usize, spare: KeeperId) -> Result<()>
Writer::reconfigure_lost(&self, stream: StreamId, lost: KeeperId) -> Result<Reconfiguration>  // Reconfigured | Degraded | Lost; spares from placement::spare
Writer::enroll(&self, member: Member, zone: String) -> Result<()>  // journal stream
Writer::retire(&self, keeper: KeeperId) -> Result<()>
Writer::stats(&self) -> WriterStats
```

`keepers` gives the addresses known from `journal_url`. The roster itself comes from the
journal chain. `enroll` and `retire` append `Enroll` and `Retire` links to the journal
stream, sealing it at `promised + 1` when the writer holds no epoch on it, so the
operator needs no epoch.

`trim_with_bookmark` advances the retained floor and attaches the LSN of one retained record already covered by the published head.
The keeper installs the floor and bookmark in the same durable trim transition.
The consumer chooses the same bookmark for a given floor, including after an ambiguous trim or writer takeover.
A later plain trim advances to an unmarked floor.
Seal recovery and replica synchronization carry the bookmark of the selected floor.
The completing `Sync` carries the selected floor and bookmark, and the keeper refuses completion below the greatest staged floor.
A lagging keeper can learn the floor before fetching the record it names.

`observed_head` uses a fresh observer quorum and reports `{ through, first_retained, bookmark }` from one eligible keeper's committed view.
Of the views confirming the read index it selects the greatest floor, then the greatest head at that floor.
It waits for that view to cover any bookmark before returning it.
A disagreement at the selected floor fails closed.
Consumers decide what the record means.
A later trim can race further reads, which must re-observe the retained floor on `Trimmed`.

`confirm_writer_head` samples a fresh quorum for the calling writer's exact proposal
and sealed epoch on a stable ensemble. A successful result covers both the published
head and the writer's authority during the call. A higher seal fences the prior writer
even if the head stays at the same position. Ordinary `head` can still observe the head
after that fence.

---

## 11. RTDB alignment

| Requirement | Where it is met |
| --- | --- |
| A1: authority records take no consumer position | Section 3 |
| A2: read fallback | Section 5.5 |
| A3: `append_batch` prefix-committed, identical retry, `Conflict` on overlap | Section 6.1 |
| A4: timed originals without sessions | Section 6.3 |
| A5: create-once, never reused | Sections 4.2 and 4.12. IDs are content-addressed. RTDB builds the genesis (`Writer::genesis()`), appends the database-to-genesis mapping to its control stream **before** calling the idempotent `create(genesis)`, and re-creates any recorded genesis on restart. The control stream's own genesis and ID go in the RTDB binding. |
| A6: one opaque anchor with `journal`, `independent_of`, `verify` | Sections 4.1 and 10.2 |
| A7: seal identity; at most one fence per move | Sections 5.4 and 5.6 |
| A8: survivor-certified heads, `certified_cut`, salvage reads and archive, `survivors` | Sections 4.4 and 9. RTDB's `certified_cut` is `survivors()[i].cut`. |
| H1–H9 | Section 13 |

---

### 11.1 What the consumer owns

The journal does not do these, but must not prevent them:
- **Checkpoints** are ordinary records.
- **Pins** for branches, exports and long reads are ordinary records appended by the stream's writer.
- **Object files** use never-reused, epoch-scoped keys, collected by reachability.
- **Encryption and key generations** belong to RTDB. The journal stores ciphertext only.
- **Writer takeover:**
  - A writer is replaced only after its lease record in the stream has lapsed (plus drift), or after it released the stream with a `Lease { until: now }` record. Reachability failure alone triggers no seal.
  - The writer appends a lease record only while idle, since commits prove it is alive. Parked databases need none.
  - A candidate reads the stream through `head` before sealing.
- **Catch-up before serving:** after `seal` returns head `n`, a new writer applies through `n` before serving. The conformance suite states this as a consumer obligation.
- **Erasure** is completed by key destruction in the key authority, after closing outstanding key grants.
- **Timed physical effects** use consumer-ordered `Settle` or `Refuse` records. RTDB owns cutoff selection and state-machine decisions. The optional provider proof certifies the original durability event for the exact opaque record.

---

## 12. Operations

### 12.1 Configuration

Keeper (`logkeeper keeper --config FILE`):

```json
{ "keeper": "UUID", "zone": "eu-north-1a",
  "listen": "0.0.0.0:5448", "metrics_listen": "127.0.0.1:9448", "data": "/var/lib/logkeeper",
  "tls": { "certificate": "PATH", "private_key": "PATH", "ca": "PATH" },
  "history": { "keys": ["/etc/logkeeper/history-2026-11.pk8"] },
  "clock": { "...": "the timed-original clock mount; see deploy/README.md" },
  "clients": ["urn:logkeeper:client:NAME"], "writers": ["urn:logkeeper:client:NAME"],
  "limits": { "stream_quota_bytes": 8589934592, "max_record_bytes": 33554432,
              "round_bytes_per_stream": 4194304, "round_requests": 64 } }
```

- The last key in `history.keys` is the keeper's newest key, the one used after
  rotation. A key equal to the TLS key or the attestation key is refused.
- `sync_mode` (`"full"`, the default, or `"fsync"`) selects how durable writes reach stable
  storage. On Apple platforms only `"full"`, which issues `F_FULLFSYNC`, survives power loss.
- `scrub` (`enabled`, `bytes_per_second`, `interval_secs`; on, 32 MiB/s and 86,400 by
  default) sets the background scrub of section 15.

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
| `logkeeper keeper --config FILE` | Serve the keeper. |
| `logkeeper keeper inspect --config FILE [--stream ID] [--json]` | Offline. Streams with view, role and chain tip. For one stream: its chain, view, ledger and certified head. |
| `logkeeper keeper verify --config FILE [--json]` | Offline. WAL, pack and index checksums; ledger roots against certified heads; chain certificates. |
| `logkeeper keeper forget --config FILE --stream ID` | Offline. Reclaims a lost stream's survivor copy (section 9). The copy is lost when its records are dropped while its chain still names the keeper, which a `Discard` never leaves, so the mark needs no stored state; `inspect` and `logkeeper_streams{role="lost"}` derive it. |
| `logkeeper journal init --url URL --tls DIR --out ANCHOR` | Once per journal. `URL` names exactly three endpoints, each in a distinct zone. Init learns any omitted UUIDs from the keepers' mutually authenticated certificates. Their `Enrollment` replies and proofs of possession determine the journal genesis. Init creates the journal stream on the three keepers, writes a new anchor file and prints the initial named URL. `DIR` holds a writer's `certificate.pem`, `private-key.pem` and `ca.pem`. |
| `logkeeper journal enroll\|retire --config FILE --keeper UUID` | Roster changes and key rotation (section 4.10). |
| `logkeeper journal enroll --config FILE --keeper UUID --zone EXPECTED_ZONE` | Add capacity. The staged URL must route to the certified roster and the candidate, with one authenticated UUID per address. The candidate must report the expected bootstrap zone and prove possession of its key. Certify the exact addition under the original anchor, or succeed without writing if that entry is already certified. Print the staged URL on success. |
| `logkeeper repair --config FILE [--lost UUID]` | Section 5.6. |
| `logkeeper dev [--keepers 3] --dir DIR [--principal URI]...` | H7. Starts loopback keepers and writes `url`, `anchor` and client credentials (`DIR/clients/NAME/`) to `DIR`; a second run reuses them. Built with feature `testing`. |

### 12.3 Metrics and alerts

The keeper serves Prometheus text at `/metrics` on `metrics_listen`, over plain HTTP
(`src/stream/keeper/metrics.rs`).

| Keeper metric | Type |
| --- | --- |
| `logkeeper_wal_round_seconds` (sync and round signature included) | histogram |
| `logkeeper_mutation_before_wal_seconds` (keeper queue entry to first WAL write) | histogram |
| `logkeeper_payload_reads_outstanding`, `logkeeper_payload_read_charged_bytes` | gauge |
| `logkeeper_wal_uncheckpointed_bytes`, `logkeeper_wal_uncheckpointed_limit_bytes` | gauge |
| `logkeeper_disk_free_bytes`, `logkeeper_disk_total_bytes` | gauge |
| `logkeeper_requests_total{kind, outcome}` | counter |
| `logkeeper_streams{role = member \| learner \| departed \| deleted \| lost}` | gauge |
| `logkeeper_stream_quota_used_ratio_max` | gauge |
| `logkeeper_ledger_incomplete_streams` | gauge |
| `logkeeper_certified_lag_records_max` (head minus stored certified size) | gauge |
| `logkeeper_quarantined_streams` (streams lost to a damaged WAL frame, section 15.2) | gauge |
| `logkeeper_corrupt_total` | counter |
| `logkeeper_damaged_records` (committed records the scrub found damaged and no client restored) | gauge |
| `logkeeper_repaired_records_total` (damaged records rewritten durably by `Restore`) | counter |
| `logkeeper_history_keys{state = newest \| referenced \| unreferenced}` | gauge |

The repairer exports the gauges `logkeeper_repair_keepers_lost`,
`logkeeper_streams_degraded`, `logkeeper_streams_lost`, `logkeeper_repair_pending`, and `logkeeper_repair_incomplete_listings`,
and the counter `logkeeper_reconfigurations_total{outcome}`. `Writer::stats()` gives the
degraded streams, the reconfigurations in progress, done and failed, the barrier stalls
and the certification lag. RTDB exports these.

**Alerts** (`deploy/prometheus/logkeeper-alerts.yml`, tested by `logkeeper-alerts.test.yml`
with `promtool test rules`):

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

The Grafana dashboard (`deploy/grafana/logkeeper.json`) shows these series.

### 12.4 Durability module

`src/stream/keeper/durability.rs` holds `SyncMode`, the process mode and `sync_file`. The
keeper's timed-original mount is `ClockConfig` (the `clock` section), with no trust file:
attestation keys come from the chains.

### 12.5 CI for the proofs

The `test` job of `.github/workflows/test.yml` builds and tests the workspace. The `proofs`
job checks the proofs, with the toolchains pinned in `verification/verus/README.md` and
`verification/lean/lean-toolchain`.

| Step | Command and scope |
| --- | --- |
| Wire | `python3 verification/check_journal_wire.py` checks the tables of section 7 against `src/stream/wire.rs`. |
| Verus | `python3 verification/verus/run.py --verus $VERUS stream_chain stream_keeper stream_proposer stream_wal stream_writer`, each area's baseline and every production control. |
| Link | `python3 verification/link/run.py`: Lean equivalences generated from the live Verus specs, with controls. |
| Lean and TLA+ | `python3 verification/119-stream-journal/run.py` builds the Lean package, checks every theorem count and mutation control, and runs TLC on `StreamJournal.tla` for every scenario, including the endgame `reconfigure` and `takeover`. Negative controls must fail. |
| Traces | `python3 verification/lean/run_stream_traces.py --seeds N` replays the simulator's keeper effects in Lean and mutates real rows to check that each guard rejects its control. `python3 verification/lean/run_stream_io_controls.py` weakens the I/O proofs. |

The `test` job simulates 10,000 seeds (`LOGKEEPER_SIM_SEEDS`). A failing seed is pinned as
`seed_<n>_<event>` in the same module.

### 12.6 Deployment

The deployment launcher mints each keeper's UUID and history key on first boot, beside the
journal on the instance store: a lost disk is a new keeper. The Terraform module
(`deploy/terraform/logkeeper-cluster`) therefore cannot name them. It outputs
`journal_init` with the three bootstrap `keeper_endpoints`, two SSM parameter names and
an initializer policy. `deploy/init-journal.sh` runs `logkeeper journal init` once with a
writer's credentials, saves the result and publishes it to SSM. The saved result can
resume an interrupted publication. After both parameters are published and Terraform
refreshes, the module outputs the initial `journal_url` and `anchor` (base64).
The module provisions additional capacity in fixed slots in the three bootstrap zones.
Operators stage a named route for each new keeper before certifying its roster entry.
Existing streams admit it through the certified learner path.
[Deployment and N-1 sizing](../deploy/README.md#add-keeper-capacity).

---

## 13. Public test harness (H1–H9)

`logkeeper::stream::testing`, behind feature `testing`.

| # | API |
| --- | --- |
| H1 | `Cluster::start(Options { keepers: 3, spares: n, zones, limits, principals })`: in-process keepers on loopback TLS, with a generated CA, identities and history keys. `journal init` runs, giving an anchor file. Also `url()`, `anchor()`, `credentials(principal)` and `journal(principal) -> Writer`. |
| H2 | `Cluster::in_memory(Options)`: the same API over an in-memory `Transport`. Deterministic and socketless, with a seed. It serves batch, timed and history calls without sockets. |
| H3 | `stop(k)`, `restart(k)`, `wipe(k)` (new identity), `partition(principal, k)`, `heal()`, `slow(k, delay)`, `repair_now(lost) -> Report`, and `move_stream(stream)`. Keepers never talk to each other, so a partition separates a client principal from a keeper. `move_stream` seals with a second identity and reconfigures, so the active writer sees one `Fenced`. Faults sit between the harness's journals and the keepers, over TLS and in memory alike. |
| H4 | `Options::timed()` installs a test clock authority, receiver certificate and attestation keys. `Options::timed_for_receiver(certificate_sha256)` authorizes exactly the supplied receiver certificate digest. Also `shift_timed_clock(micros)` and `late_sample()`. |
| H5 | `foreign_anchor()`; a second `Cluster` started with `Options::independent()` for control-versus-application independence; `tamper(&mut Archive \| &mut Cut)`. |
| H6 | `FaultJournal<J: Journal>` (and `History` when `J` serves it): `inject(Call, Fault)` and `inject_at(Call, n, Fault)` inject `Delay`, `Unavailable`, `DropReply` (issued, then `Unavailable`), `Fenced`, `Conflict` or a regressing `head()` at chosen calls. |
| H7 | `logkeeper dev` (section 12.2). It uses `Cluster::start` and persists to `--dir`. |
| H8 | `journal_contract::conformance::run` passes against both `Cluster::start` and `Cluster::in_memory`: `Cluster::conformance()` on a cluster started with `Options::conformance()`. |
| H9 | `lose(&[k])` leaves survivors holding their stored certified heads. `uncertified_tail(stream, n)` commits `n` appends and suppresses the piggyback. `forge_certified_head(k, stream)` writes an invalid head into one keeper's view. |

`Cluster` also gives `metrics_address(k)` (section 12.3), `config_file(k)` for the
offline CLI, `data_directory(k)`, `genesis(nonce)` and `rotate_key(k)`. In memory the
keepers keep their WAL in a temporary directory; a seed fixes every identity, key and
the journal ID.

---

## 14. Names

One name per concept, in code, docs and on the wire:

| Concept | Name | Formerly, or not to be confused with |
| --- | --- | --- |
| unit of acceptance | **entry** (`Entry`) | `timed::Entry` (ordinary or timed), now the general enum |
| node-level multi-request frame | **envelope** (`Envelope`) | `Request::Batch` / `Reply::Batch`, which collide with batch append |
| records of one `append` | **batch** | — |
| signed Merkle statement | **tree head** (`TreeHead`); with a size cut: **cut** (`Cut`; RTDB `AuthenticatedCut`) | `authenticated::Head`, which collides with head as an LSN; `SignedHead` |
| authority sequence | **chain**, **link** (`Chain`, `Link`, `LinkIndex`) | authority chain and revision |
| proof's authority bundle | **authority** (`Authority`) | `Certification` |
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
| majority size | one **`QUORUM`** in `writer::decision` | duplicate `authenticated::keys::QUORUM` |
| idle-stream repair process | **repairer** (`logkeeper repair`) | "sweeper" |
| recovery from a survivor | **salvage** | `keeper salvage` |

---

## 15. Keeper storage and qualification

One append-only segmented WAL per keeper carries all streams.
A frame records length, CRC, stream and fragment boundaries.
An entry fragment also carries a header check, the CRC of its frame length, stream and flags, so a frame whose body is damaged still names its stream and its extent (section 15.2).
Commit, takeover, and background envelopes reserve request slots and encoded bytes in independent ingress budgets before entering the ordered decision queue.
Each class has 4,096 request slots and can hold four, two, or one maximum-size frames, respectively.
A mixed envelope uses the lowest class of its requests and preserves their order.
An envelope that cannot reserve both resources receives `Busy` for each request.
A round takes new envelopes until it holds at least `round_requests` requests, and checks for new arrivals between physical WAL rounds while deferred work remains.
Under contention the classes receive a 4:2:1 ratio of request opportunities and 32, 16, and 8 MiB of WAL bytes per round, respectively.
Work deferred for one stream retains its place ahead of newer requests for that stream.
A round also uses at most `round_bytes_per_stream` WAL bytes per stream and fits in the current 64 MiB segment.
Large entries can span rounds and segments.
A round syncs its WAL bytes, then atomically publishes a checksummed durable end for its exact segment.
The durable end binds the segment sequence and byte offset.
Round signatures (section 4.4) and replies follow both publications.
Recovery requires the durable end for every retained segment and decodes every frame through it.
A missing or invalid end, a shortened committed segment, or a frame inside the published range whose header check fails stops recovery.
A frame whose header check holds and whose body fails its CRC quarantines its stream (section 15.2).
Only the newest segment may have bytes past its published end, which recovery discards without interpreting any frame lengths.
A continuation marker carries unfinished fragments across a physical rollover.
A fresh segment opened after recovery starts without those fragments.
The WAL Append encoder borrows fields and ordinary record runs from the domain request and emits canonical bounded protobuf fields. The replay decoder recovers the scalar coordinates and ordinary record runs. The request and its WAL fragment header use the same big-endian stream codec.
Nested timing evidence, links and certificates use their protocol decoders.
Keeper format `LKKEEP05` requires these durable ends and header checks, and fresh storage.

The WAL thread authorizes ordinary `Read` and `Recover` in that same decision order and captures the exact floor, served head, record locations and recovery links at the decision.
Only a successful round publishes the plans to the keeper's payload worker.
The worker opens packs, reads contiguous runs, checks each record's checksum and assembles the reply.
A page can stop at 4,096 records, 16 distinct packs, or 4 MiB of charged records, and continues at the next LSN.
A single larger record can still occupy a page up to the wire limit.
Recover includes the links before the next returned record, plus the links at the tail when the page reaches it.
The keeper handles empty replies and any Read watch on the decision thread.

Read and Recover still enter the ordered decision queue and count toward their round admission limits.
Each payload class has four outstanding slots across rounds, with 64 MiB reserved for Read and 192 MiB for Recover.
The keeper charges the stored record bytes, including timed evidence, 20 bytes per record and the recovery link metadata against the matching budget.
Recover also reserves up to one frame of encoding scratch, scaled to the projected reply size.
The projection of recovery links is capped at one frame of metadata charges.
The slot and byte charges cover queued plans, worker buffers and completed replies through server egress, including pipelined and enveloped replies.
An in-process call transfers ownership of the reply to its caller on return.
A full payload budget yields `Busy` for that page, preserving every other reply in an envelope.
The payload worker advances covered Read and Recover bytes with weighted deficit scheduling, with twice the quantum for Recover.
Payload calls use bounded exclusive pools, and small takeover control requests use a separate multiplexed connection from commits.
Explicit envelopes keep their request and reply ordering.
The worker and checkpoint still share the keeper's underlying I/O resources.

Page plans borrow pending bytes or pin immutable pack locations before releasing the record lock.
The checkpoint installs the new locations before preserving an open handle for any pinned old pack and unlinking it.
An admitted read can finish from that handle after a trim, replacement or deletion.
New reads use the new view, and deletion still waits for durable retirement of pack names.
Physical reclamation of an unlinked inode can wait for the admitted reads to release their handles.
Proof work, certified-suffix validation and ledger I/O retain their existing admission paths.

At a boundary with no incomplete WAL entry, a background worker copies pending retained and staged
records into a shared extent pack. The worker appends one checksummed row for each changed
stream, carrying its view, extent references and chain. A checksummed `INDEX` manifest
selects the row log, its committed length and the first WAL segment to replay. The segment
name is durable before checkpointing starts. The worker syncs the pack and the row log,
including any new names, before atomically replacing and syncing the manifest. Only then
does it retire the covered segments and obsolete files. A crash before publication leaves
the old manifest and WAL authoritative, including when the row log has an unpublished tail.
A crash after publication uses the new manifest and can finish removing obsolete files.
Each rotation uses a constant number of file and directory syncs.

Recovery checks the frames in the committed prefix and uses the latest row per stream to
resolve extent references. Superseded rows may name packs that have been reclaimed.
The worker replaces the log with one row per stream when its committed size would exceed
twice the size of the latest rows plus one segment. It writes the replacement to the
inactive log slot and retires the old log after the manifest is durable.

A delete first syncs its tombstone in the WAL. Its checkpoint copies only live records into
a new pack and retires all old packs, the superseded row log and the covered WAL before
replying. The worker also reclaims packs that lose their last reference during regular
rotation. When mixed packs occupy more than twice their live bytes plus one segment, the
next rotation rewrites them. Rounds continue during
the copy, and an idempotent delete waits if its cleanup is outstanding. Reads after a
keeper installs the tombstone are refused immediately. Removal is from the keeper's durable
file namespace. RTDB completes cryptographic erasure.

A background scrub finds damage to acknowledged data while the other members still hold
good copies. On its own thread, at a configured byte rate (32 MiB/s and one pass a day by
default), it checks every packed record against the checksum in its index entry and, where
the ledger holds the record's committed leaf, against that leaf; then each WAL segment other than the one being written, as replay
would: its length against its durable end, and every frame through that end, reporting a frame
that would stop recovery and one whose damaged body would quarantine its stream (section 15.2). It takes from the WAL thread
only the bounded, pinned record locations a page plan captures, so a concurrent checkpoint,
trim or deletion leaves it the bytes it pinned or nothing, and a vanished file is not damage.
It reports through `logkeeper_corrupt_total`, `logkeeper_scrub_findings_total{kind}`
and one log line per finding, and changes no data: replies, voting and availability do not change.

The scrub also marks each committed record it found damaged, in its pack or against its leaf, so that a client can restore it from a peer (section 5.6, step 7).
The marks live in memory, at most 1,024 per stream, and `Damaged` lists them.
A restart loses them and the next pass finds the same records again, so they need no durable format; they only steer a client, and `Restore` does not depend on them.
Raising the floor, replacing records by a Sync, a tombstone or a departure drops the marks they cover.
`logkeeper_damaged_records` counts the marks.

`Restore` accepts a copy only when its leaf, derived as the ledger derives leaves (`Leaf { stream, at, writer_epoch, SHA-256 of the payload, timing }`, with the retained record's epoch and kind), equals the leaf the keeper's own ledger holds for `at`.
The ledger holds leaves of committed records only, and their root is the one the keeper signs and a majority certifies, so the keeper checks the copy against history it already holds rather than against the caller.
Leaf equality gives byte equality under SHA-256: an ordinary record's leaf carries the digest of its bytes, and a timed original's carries the digest of its payload and of its evidence, which must also be canonically encoded.
The copy must have the record's length.
A `Restore` therefore never adds, removes or reorders a record, and never changes a position's content: it touches neither the WAL, the view, the promise, the vote, the head nor the ledger.
The caller is not trusted for content, and the daemon's own check against the certified leaf only spares a keeper copies it would refuse.

The keeper installs the copy in memory as a pending record and answers after the next checkpoint has packed it and durably replaced the manifest.
The checkpoint writes the copy to a new pack and never writes into an existing one, so a crash before the manifest is replaced leaves the old index authoritative, with the damaged copy still referenced and found again by the next scrub, and a crash after it leaves the restored copy.
Neither leaves a mixture of the two.
The damaged bytes stay in their old pack until regular compaction reclaims it, unreferenced by the record.
`logkeeper_repaired_records_total` counts the copies made durable.

Startup loads the index and replays its suffix before serving. Index loading reads record
metadata without scanning packed ciphertext. Startup schedules any resulting checkpoint
work in the background. When the uncheckpointed WAL reaches four segments' worth of bytes,
keepers finish the admitted batch and ask new mutations to retry until checkpoint progress
frees space. Observations keep running. The replay bound is 256 MiB plus one admission of
whole, wire-bounded envelopes and their WAL framing. The suffix charge is restored on
restart, so repeated crashes cannot reset this limit. Each stream has a static quota. Trim
can advance the floor without available quota.

### 15.1 Storage premises and deployment qualification

Qualify these premises on each deployed filesystem, mount, kernel and device combination.
Cut power or use an abrupt reset with equivalent storage fault semantics on the same
device, reopen the keeper, and record the surviving names and exact bytes. The
[deployment qualification](../deploy/README.md#qualify-fsync) defines the observer, fault
controls and evidence to retain.

| Premise | Qualification test |
| --- | --- |
| A successful file sync preserves the file's written bytes and length, including a truncation. | Reset after acknowledged rounds and at the WAL, pack, row log, manifest temporary file, and recovery truncation sync boundaries. Compare retained bytes and lengths against the observer. Check that appending an unpublished row log tail preserves the committed prefix. The reply-before-sync build must fail acknowledged-record reconciliation. |
| A successful directory sync preserves preceding creations, renames, and removals in that directory. | Reset after the segment-name, pack-name, row-log-name, manifest-name, and retirement directory syncs. Verify that the recovery boundary, the selected row log and every referenced pack exist, and that durably retired names stay absent. |
| Same-directory rename atomically replaces the manifest. Between rename and directory sync, recovery may see either complete manifest. | Reset around the temporary manifest file sync, rename, and parent directory sync. Before rename the old manifest and its selected prefix must open. After rename and before directory sync either complete manifest may open, with its referenced storage intact. After directory sync only the new manifest may open. Compare both paths against the same observer history. |

The keeper's byte proofs use a single checksum premise. The shipped
`crc32fast` backend computes the IEEE CRC-32 defined in
[RFC 1952 §8](https://www.rfc-editor.org/rfc/rfc1952#section-8) over the
input octets in order, including when supplied in multiple
[`Hasher::update` calls](https://docs.rs/crc32fast/1.5.0/crc32fast/struct.Hasher.html).
The proofs reject a checksum that differs from the checksum of the received
bytes. Different bodies can share a CRC.


### 15.2 A damaged WAL frame costs one stream

A damaged frame inside the published range costs the keeper the streams it may have changed, not its identity.
Recovery distinguishes two kinds of damage.
- **Header damage.** The frame's header check fails, so neither its length nor its stream can be trusted and no later frame in the segment can be located.
  Recovery stops, as before, and the keeper is replaced like a lost disk.
- **Body damage.** The header check holds and the body fails its CRC.
  The frame's stream is **quarantined**: recovery skips every frame of that stream, drops its checkpointed and replayed state, and continues with the next frame, whose position the checked length gives.

The quarantined set is stored in `DATA/QUARANTINE`, a magic, the sorted stream IDs and a CRC.
Recovery publishes it atomically before the keeper serves, and so before any checkpoint can retire the damaged segment.
A crash before that publication finds the damage again.
A damaged `QUARANTINE` file stops recovery.
From then on the keeper answers every request naming a quarantined stream with `NotFound`, including `Create`, `Join`, `Seal`, `Chain`, `Discard`, proof reads, `StageOriginal` and `Restore`, under its identity for good, and leaves it out of `List` and `Damaged`.
`logkeeper_quarantined_streams` counts them.

**Safety.** Let `K` be the keeper and `X` a stream that a body-damaged frame names.
1. *Every other stream recovers its exact durable image.*
   Each frame's extent comes from a length its own check covers: the body CRC for an intact frame, the header check for a damaged one.
   So every intact frame is located and decoded exactly as before the damage.
   Fragments are demultiplexed per stream, and replay is a fold per stream: applying an entry changes only its own stream.
   A stream with no damaged frame therefore keeps every promise, acceptance, link, certified head and own share it held, and `K` meets every obligation for it as after an undamaged restart.
   The Lean model states this as `quarantine_keeps_intact_streams` and `replay_reads_only_its_stream` (`StreamWAL.lean`).
2. *For `X`, `K` behaves as a member that crashed and never returned.*
   Its replies before the damage stay true statements about that moment.
   After it, its only reply is `NotFound`, which carries no promise, no vote, no acceptance and no share.
   An election counts only `Sealed` replies that carry its own promise, and an append quorum counts only acceptances, so `NotFound` counts as a missing member.
   - *Promise monotonicity* holds because `K` never promises `X` again, so it cannot promise a forgotten epoch twice or promise below it.
   - *The committed prefix* holds because `K` never reports a history of `X` again, so it cannot vote for a history shorter than one it helped commit.
     Every committed entry was accepted by a majority, and a crash-stopped member is within the fault model: `X` is lost only when a second member is lost (section 9), exactly as when `K` refused to open.
   - *The no-fork theorem* (section 4.8) holds because `K` signs no statement about `X` again, and its earlier shares were over state it held.
   - *Rejoining* cannot reuse the forgotten state, because `K` refuses `Join` and `Create` for `X`.
3. *The quarantine restricts the new-identity rule of section 5.2 to the streams that need it.*
   Every keeper obligation is a statement about one stream: a promise, an acceptance, a link, a share or an admission.
   A fresh identity discharges them by making every stream fresh on the keeper.
   Point 1 shows that only the streams named by damaged frames can have lost state, and point 2 discharges those.

A live writer treats `NotFound` from a member as loss (section 5.2) and replaces that copy alone, so a body-damaged frame costs one stream's move instead of the keeper's.
The repairer acts only on keepers it cannot reach, so an idle quarantined stream runs on two copies until its writer appends again or an operator runs `logkeeper repair --lost` for the keeper (section 18).

**Why the header check is needed.** Without it nothing short of a new identity is sound.
The body CRC covers the stream ID and the length together with the payload, so after a mismatch neither is known.
Any stream could then have had an entry in the frame, including one whose only entry it was, such as a `Join` with its promise, which no other frame, checkpoint row or peer records on this keeper.
No stream can be shown unaffected, so per-stream quarantine reduces to quarantining every stream.
Locating later frames by scanning for one whose CRC holds is also unsound, because records are opaque and can contain valid frames.

**Damage still refused.** A failed header check, a damaged continuation marker (which carries no header check), a short segment, a damaged durable end, checkpoint, row log, pack or `QUARANTINE` file all stop recovery.
A body whose damage leaves its CRC unchanged is accepted, as under the single checksum premise of section 15.1.

---

## 16. Verification

Run everything from the repository root; section 12.5 lists what CI runs.

- **Lean** (`verification/lean`, package `Logkeeper`). The per-stream keeper and writer
  protocol refines `PrefixAgreement` and `DurableAcceptor`: ballot = epoch, `prepared` =
  sealed, `report` = the seal reply, `RankLE` = the `(synced, tail)` winner key.
  `StreamJournal` proves the five contract properties with [Study 29](29-read-index/report.md)'s
  read index for `head`. `StreamReconfiguration` proves the chain results of section 4.8
  over entries: one record per LSN and one link per index, the publication-cut bound, a
  certificate's genuine share, the admission's two-copy guarantee, and uniqueness of
  content-addressed IDs under a collision-resistance hypothesis. `StreamIO`, `StreamWriter`,
  `StreamHead`, `StreamRead`, `StreamRecovery`, `StreamProposer`, `StreamRpc`, `StreamWAL`
  and `StreamTrace` refine the I/O automaton, the writer's decisions, the keeper's WAL and
  the simulator's traces.
- **TLA+** (`verification/119-stream-journal/StreamJournal.tla`). One specification with
  scenarios `rules`, `rank`, `protocol`, `wal`, `handoff`, `retention`, `capacity`,
  `replacement`, `reconfigure` and `takeover`, with a reachability witness and a negative
  control for each guard. [Study 117](117-shared-wal/README.md) models the shared WAL, and
  [Study 118](118-holds-vs-grace/README.md) the consumer's holds against the journal's grace.
  `run.py` states each check and its expected outcome in
  [`119-stream-journal/EXPECTED.md`](119-stream-journal/EXPECTED.md).
- **Verus** (`verification/verus`). Production decisions, each with named controls that
  mutate shipped source: `stream_keeper` (the keeper's rules and retained-range arithmetic),
  `stream_writer` (acknowledgement, seal ranking, publication bounds, head freshness and
  quorum), `stream_proposer` (the two-majority rule, seal quorum and the `Fenced` report),
  `stream_chain` (link and signing rules) and `stream_wal` (WAL, pack and index byte
  formats). [`verification/link`](link/README.md) regenerates Lean predicates from the live
  Verus specs and proves them equivalent to the Lean reference.
- **Wire.** `verification/check_journal_wire.py` keeps the tables of section 7 equal to
  `src/stream/wire.rs`, with omission controls.
- **Conformance.** `journal-contract`'s suite runs against `Cluster::start` and
  `Cluster::in_memory` (section 13) and checks linearizability with a history checker.
- **Deterministic simulation.** `seeded_stream_journal`, `seeded_reconfiguration` and
  `seeded_keeper_loss_repair` run the shipped keeper, writer and repairer under seeded
  faults: crashes, reordering, loss, torn writes and partitions. `LOGKEEPER_SIM_FIRST_SEED`
  and `LOGKEEPER_SIM_SEEDS` select the range ([simulation notes](simulation/README.md)).
- **Measurements.** [`verification/measure`](measure/RESULTS.md) holds the benchmark harness and its
  results.

---

## 17. Owner decisions

- **D1 (decided). Content-addressed IDs, no registry.** `create()` returns
  `StreamId = H(genesis)`, and uniqueness rests on collision resistance. This removes a
  second agreement protocol from a journal whose whole point is having none.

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

---

## 18. Where the build differs from the design

- **`enroll` and `retire` take no epoch.** `Writer::enroll(member, zone)` and
  `Writer::retire(keeper)` seal the journal stream at `promised + 1` when the writer holds
  no epoch on it (section 10.3).
- **Keepers do not mint their own identity.** The `keeper` binary reads its UUID and history
  keys from its configuration. The deployment launcher (`deploy/terraform/logkeeper-cluster/keeper.sh`)
  mints both on first boot, beside the journal.
- **`keeper forget` stores no mark.** A copy is lost when its records are dropped while its
  chain still names the keeper. `inspect` and `logkeeper_streams{role="lost"}` derive that.
- **The seal's stale rule is narrower.** A keeper refuses a seal as `Stale` only when a link it
  committed after the proposer's `chain_head` is a `Reconfigure`. Newer `Seal` links are
  adopted by the election (section 5.5).
- **Every keeper keeps its own share of each link it commits**, and serves it with `Chain` and
  `Stale`; a restart before a checkpoint signs the committed links again. Writers merge the
  shares that different members serve.
- **A learner accepts entries** like a member, so a `Reconfigure` link reaches the joiner on
  its learner lane in parallel with the members.
- **`Enrollment` is a node-level request** (request tag 26, reply tag 24).
- **`Reply::{Sealed, Synced, Appended}.shares` is a list of one-share certificates**, one per
  statement, so the writer merges identical statements without recomputing a root.
- **Timed `trust_file` is gone from the deployment too.** The launcher binds the `clock`
  section from the installed profile and keeps no commissioning marker.
- **The repairer does not find quarantined copies.** It replaces copies on keepers it cannot reach,
  so an idle stream quarantined on a reachable keeper waits for its writer, or for
  `logkeeper repair --lost` on that keeper (section 15.2).
- **The publication simulation's coverage** has no `certified head piggybacked` or
  `lone survivor salvage` event yet. Both properties are covered by writer and keeper tests
  (`writer::tests::certify`, `writer::tests::history`).
