# HEADS-v1: writer-signed heads where equivocation is evident

Status: requested by RTDB's storage session (RTDB `90013ed2c6`, `71d54bd520` already code against it) for
Bijection's rollback-trust feature; approved by the design partner 2026-12-04 with the binding conditions in H2, H6 and
H7, and RTDB's three later asks (H1 `previous_last`, H8, H9). **Built (unverified)**: spec `a264baff`, `f1e094c0`;
contract and law `fc8c8db8`; keeper `809fbad6`; client `3b13ca98`; testkit and conformance `2fc2ec3f`; evidence fix
`3577a772`. Nothing is compiled, run or proved until the final pass
(`VERIFY-DEBT.md` § HEADS-v1; `docs/endgame/TRACE.md` § HEADS-v1).

## Goal

A consumer that remembers one writer seal of a segment can later tell, from seals alone, whether the history it is
shown extends the one it saw. Each seal names the chain digest at the previous batch end, so the seals of a segment
form a hash chain under the writer key. Two seals signed by the same writer key that disagree about one position
are evidence of equivocation that anyone can check without the records.

## H1. Seal hash chain (normative)

- `BatchSeal` gains `previous_last: Lsn` and `previous: Digest32`: the last position of the previous batch in the
  segment and the chain digest there; for the segment's first batch `base - 1` and `chain_base(segment)`. A seal's
  batch is `(previous_last, last]`, so a client checks `previous_last < cut <= last` from the seal alone. A beacon
  of a segment with no batch yet (`last = base - 1`) carries `previous_last = last` and `previous = chain =
  chain_base(segment)` (an empty batch).
- Signed payload in `logkeeper/batch/v3\0` (`SignKind::Batch`): `segment u128 ‖ last u64 ‖
  previous_last u64 ‖ previous 32 ‖ chain 32 ‖ plain_root 32 ‖ commit u64` (136 bytes, before the context).
- Canonical encoding (`BatchSeal::put`, `BatchSeal::decode`): `last ‖ previous_last ‖ previous ‖ chain ‖
  plain_root ‖ commit ‖ signature`; **`BATCH_SEAL_BYTES = 184`**.
- `BatchSeal::sign_batch(signer, segment, last, previous_last, previous, chain, plain_root, commit)` and
  `logkeeper::sign_seal` take the same fields.
- A seal is well formed only if `previous_last <= last`, and `previous_last == last` only for the empty beacon
  (`law::seal_span_valid`).
- Re-signing a batch end (a beacon, `Writer::committed_seal`, `Writer::committed_seal_holding`,
  `Writer::checkpoint`, a predecessor's committed seal) keeps that batch's `previous_last`, `previous`, `chain` and `plain_root`: the
  writer's batch ends record `(last, previous_last, previous, chain, plain_root)`, and a beacon re-signs the stored end.
  **A keeper enforces it (RTDB P29):** a seal sent at the `last` of a seal the keeper holds is admitted only if it
  keeps the held seal's `previous_last`, `previous`, `chain` and `plain_root` (`law::reseal_admission`, `BatchSeal::reseals`);
  otherwise it is refused with the definite `SegRefusal::Equivocated { held }`, `held` the original seal at that
  end, which equivocates with it (H7, same `last`). Example: base -> A@1, A -> B@2, then B@2 re-signed with
  `previous = base` (span `(0, 2]`, or `(1, 2]` with another `previous`) is refused with the original B@2.
- The v3 seal ships in contract package 0.3.0 and requires `LOG_FORMAT = 18`. Its encodings use
  segment ID v19, head v18, inclusion proof v17, segment wire `0xEB`, WAL `LKSEGW23`, keeper
  checkpoint tags `LKCUT004` and `LKSLOT04`, and conformance history v18. Readers refuse earlier formats.

## Plaintext commitments

RTDB supplies `Record::plain_commit` on every append. It is an opaque 32-byte value. RTDB chooses
the evidence, salts and commitment calculation, and checks that the evidence and opening produce
the supplied commitment. Logkeeper carries the value alongside the ciphertext and authenticates
its position separately from the ciphertext chain. The honest writer derives both from the same
ordered records. The ciphertext leaf and chain calculations are unchanged.

Use SHA-256 with these domains. Here `lsn` is an unsigned 64-bit big-endian position.

| Tree input | Digest |
|---|---|
| One commitment | `H("logkeeper/plain-leaf/v1\0" ‖ lsn ‖ commit)` |
| Internal node | `H("logkeeper/plain-node/v1\0" ‖ left ‖ right)` |
| Empty batch or empty beacon | `H("logkeeper/plain-empty/v1\0")` (`EMPTY_PLAIN_ROOT`) |

For `n > 1`, split the ordered leaves at the largest power of two strictly below `n` (RFC 6962).
For three leaves the root is `node(node(L1, L2), L3)`. The signed span fixes the size
`last - previous_last`. A `PlainCommitmentPath` contains the zero-based `index` and the sibling
hashes in leaf-to-root order. The verifier derives the directions from the signed size and
`lsn - (previous_last + 1)`, checks that index against the path, and consumes exactly the nodes
required by that shape.

`SegmentReads::plain_batch(&segment, at)` returns a committed `PlainBatch { seal, commits }`.
Use `PlainBatch::path(at)` to build a path and
`BatchSeal::verifies_plain_commitment(&genesis_header, at, &commit, &path)` to check the opening's
commitment under the writer's public signing key from an authorized genesis. The latter checks
signature and inclusion. It does not establish that the supplied genesis is authorized, that a batch
was committed, or that a plaintext opens the commitment. Neither path construction nor signature
and inclusion verification need the segment data key `K_S`.

Keepers retain the commitments and their signed batch spans when trim removes ciphertext, including
through WAL replay and slot compaction. Reads that end inside a batch may bring back its seal on
a later page. The keeper supplies the leading commitments for the first seal whose end is on a
page when that batch starts before the page. A keeper checks a stored batch before serving it.
Repair, client reads, WAL replay and checkpoint load recompute the root from the complete ordered
commitments when admitting the batch. A mismatch refuses the batch as a writer-fault incident.
When there is no second signed seal, reads report `Refusal::Equivocated { held: None, sent }` with
the disputed seal. Only two independently verifying and disagreeing seals establish H7 evidence.
A whole-segment drop removes the keeper copy. For offline custody, retain the authorized genesis,
seal, commitment and path before the drop.

A fence-only end (FenceBacked) has keeper signatures on the fenced ciphertext cut. It carries no
writer signature on a plaintext root and supplies no plaintext evidence.

## H2. Keeper admission of `previous` (normative)

A keeper checks an Append, Beacon or Repair seal's `previous` against its own chain at the batch's `at - 1`, which
is the seal's `previous_last` (`law::previous_admission`):

| The keeper holds its chain at `previous_last` | `previous` equals it | Answer |
|---|---|---|
| yes | yes | admit (as before) |
| yes | no | **definite** refusal `SegRefusal::Equivocated { held }`, nothing stored |
| no | — | not definite: no refusal from this check (see below) |

A keeper holds its chain at the positions `[base - 1, accepted]`.

- **Append:** the seal must have `previous_last + 1 == at` and `last == at + len - 1`. Otherwise it is `Malformed`:
  the request contradicts its own seal. The position check comes first (`law::held_prefix`), and a batch past
  `accepted + 1` is refused `Gap { accepted }`, the existing retryable "not yet". Once that check passes, `at - 1
  <= accepted`: **a contiguous append never lacks `at - 1` above its base** (`law::previous_held`, whose `ensures`
  asserts it with `law::held_prefix`). Below the trim base (`at - 1 < base - 1`) the keeper no longer holds the
  chain there. A duplicate batch it already holds in full is answered `Accepted` and its seal is not noted. A
  batch with new records that starts below `base` cannot occur, because trim stops at a batch end at or below
  `accepted`. If one does occur, the keeper answers `Gap { accepted }`, which is retryable and never definite.
- **Beacon:** if the keeper holds a seal ending at `last`, the beacon must re-sign it (same `previous_last`,
  `previous` and `chain`, `law::reseal_admission`; H1), else `Equivocated { held }` with that seal. It is then
  checked against the chain at `previous_last` when held. If the keeper also holds `last`, the beacon's `chain`
  must equal its chain there. A duplicate Append's seal is checked against a held seal at its `last` likewise. A beacon whose `previous_last` lies above `accepted` (a lagging keeper) cannot be
  checked: the keeper notes the commit index as before and answers its `State`, the not-yet answer, never a
  refusal.
- **Repair:** each seal that covers the new records (chain matches, `law::seal_covers`) is checked against the
  chain at its `previous_last`, from the keeper's own chain or from the chain the repair's records reach. A
  covering seal whose `previous_last` is not held is not covering (not definite).

`SegRefusal::Equivocated { held: Option<BatchSeal> }` (wire code 18, followed by an optional seal) carries a held
writer seal when the pair demonstrates the disagreement (`BatchSeal::equivocates`, H7). A failed reseal check
provides the original seal at `last`. For a refusal based on the keeper's records, a held seal must sign a
different digest at the disputed position through its `previous` or `chain` field. A keeper holding `(0, 1]`
and `(1, 3]` that receives `(1, 2]` with the right `previous` but another chain at 2 still refuses it with
`held: None`. Position 2 lies inside the second held batch, whose seal signs digests at 1 and 3. The requester
holds the seal it sent, and the client hands the available evidence to the writer's caller ("Equivocation reaches
the writer", below). A writer that receives the refusal must reseal the segment.

## H3. `SegmentReads::latest_seal`

`fn latest_seal(&self, segment: &SegmentRef) -> BoxFuture<ReadResult<Option<BatchSeal>>>`: one query round of the
segment's members, the same quorum rule as `query`. The answer is the verified writer seal (`genesis.segment_key`,
`SignKind::Batch`) with the highest `last` at or below the quorum's committed position (`Query::commit`, capped at
`target`), taken from the responders' `SegState::{tip, signed}`. When the quorum is all unfenced and `commit >=
target`, that is the seal at `target`. `None` when no responder holds a record (an empty segment) or nothing is committed yet. If the quorum carries no
verifying seal at or below its committed position (its states name only later batches), the answer is
`Unreachable`, which is retryable. It never fences, never seals, and writes nothing. Refusals are `query`'s
(`NotInScope`, `NotFound`, `Unreachable`).

## H4. `SegmentReads::seals_after`

`fn seals_after(&self, segment: &SegmentRef, after: Lsn, max: usize) -> BoxFuture<ReadResult<Vec<BatchSeal>>>`: the
seals of batches ending in `(after, committed]`, ascending by `last`, at most `max`, from one keeper `Read` (the
next member is asked only if one does not answer). `committed` is `read`'s: the recorded end of a sealed segment,
else the query's `commit`. `SegReply::Records` already carries the seals of batches ending within the page.

- Each seal verifies under `genesis.segment_key`, and its `chain` equals the chain the page's records reach at
  `last`. A keeper therefore cannot serve a seal of other records.
- Links: `seal[i].previous_last == seal[i - 1].last` and `seal[i].previous == seal[i - 1].chain`
  (`law::seal_link`). A failed link between two verifying seals is
  `Corrupted`: it is equivocation evidence.
- `after + 1` below the keeper's base is `Trimmed { base }`. An empty answer means no batch ends in
  `(after, committed]`, or `max == 0`.
- Paging: call again with `after = ` the last seal's `last`. Then the next page's first seal must carry
  `previous ==` that seal's `chain`.
- The exact seal at a committed batch end `T` is `seals_after(segment, T - 1, 1)` (or `seal_holding(segment, T)`), available while
  `T >= base` (H6).

## H5. `HeadReads::heads`

`fn heads(&self, dbs: &[DbRef]) -> BoxFuture<Vec<ReadResult<Option<Versioned<Head>>>>>`: a default
method that calls `head` for each database, at most `HEADS_CONCURRENCY = 32` at once, with answers in input order.
It is additive: no implementation must override it.

## H6. Exact-batch anchoring (design partner's condition 2)

Custody consequences carry the seal of the exact batch they cut, never a covering tip seal: erase and revocation
receipts, terminal and fork cuts. That seal comes from `Writer::committed_seal(T)`, `Writer::checkpoint`, or
`seals_after(T - 1, 1)` while `T` is above the trim base. `committed_seal`, `Checkpoint::committed_from`,
`CheckpointEvidence::Committed`, `Predecessor::Segment.seal`, `RootBasis`, the history proof codec and the keeper WAL
all serialise the 184-byte seal. A seal at `T` re-signed by the writer keeps `T`'s batch `previous` and `plain_root`. A conformance
case (`seals_after_serves_the_exact_seal_at_a_cut`) checks that the seal `seals_after` serves at `T` and
`committed_seal(T)` agree on `last`, `previous` and `chain`.

## H7. Equivocation is evident from two seals (design partner's condition 3)

`law::seals_equivocate(a, b, same_previous, same_chain, b_follows_a, a_follows_b) -> bool` takes the spans
`a`, `b` (`law::SealSpan { previous_last, last }`) of two seals of one segment, both verifying under its writer
key. Honest batches partition the segment, and a re-signature keeps a batch's span, `previous`, `chain` and `plain_root`. So the
two seals equivocate iff one of these holds:

- they end at the same position and differ in `previous_last`, `previous`, `chain` or `plain_root`;
- one starts where the other ends (`b.previous_last == a.last`) but its `previous` is not the other's `chain`;
- their spans overlap without being equal: `max(a.previous_last, b.previous_last) < min(a.last, b.last)`.

A re-signature with a different `commit` is not equivocation. `BatchSeal::equivocates(&self, other)` computes the
inputs. For the same-end case the law’s `same_chain` input is equality of both `chain` and `plain_root`. Its caller must ensure both seals are of the same segment and both verified under its key. No records and
no keeper are needed.

## H8. `Writer::committed_seal_holding` (RTDB ask 6)

`fn committed_seal_holding(&self, at: Lsn) -> ReadResult<BatchSeal>` returns the writer's freshly signed seal of
the batch holding `at` (`previous_last < at <= last`). The batch may be in the writer's current segment (`commit`
= the writer's commit, `Uncommitted { commit }` while `commit < last`) or in a sealed predecessor whose signer this
writer still holds, a self-seal (`commit = E(P)`, refused `NotFound` if `last > E(P)`). Otherwise it answers
`NotFound`, which includes a batch end evicted from the bounded list. A predecessor this process did not write
answers `Needed { through: E(P) }`, as `checkpoint` does. `committed_seal(T)` is `committed_seal_holding(T)`
restricted to `T == last`.

## H9. `SegmentReads::seal_holding` (RTDB ask 7)

`fn seal_holding(&self, segment: &SegmentRef, at: Lsn) -> BoxFuture<ReadResult<BatchSeal>>` returns the writer's
seal of the batch holding `at`, read from the keepers. One keeper `Read` from `at` (a batch holds at most
`MAX_APPEND_RECORDS`, so its seal ends within the page). The seal is verified, its chain is checked against the
page's records, and `previous_last < at <= last <= committed` must hold. `committed` is `read`'s, except that a
fenced segment with no recorded end uses the quorum's `commit`. The segment may be live or fenced but not dropped.
Answers:

- `Trimmed { base }` once `at` is below a keeper's base;
- `Punctured` on keeper tombstone evidence or a deleted `K_S`; a missing keeper slot alone carries no evidence;
- `NotFound` when `at` is above `committed` or below `genesis.base`.

The seal is the one the keepers stored with the batch, so its `commit` field may be below `last`. Its
committedness comes from `committed`, never from that field.

## Anchoring after a drop (SEALREC-v1)

The design partner's ruling SEALREC-v1 is normative here. **After a segment `S` is dropped, an auditor can anchor
only at `E(S)`, through the quorum fence certificate, and at a `Committed` checkpoint's `through`, through the
writer seal. It can never anchor at an arbitrary cut.** RTDB therefore anchors when it issues a receipt. Each custody
receipt carries the segment's genesis and the exact writer seal of the batch it cuts, captured before the reply
(`Writer::committed_seal`, `committed_seal_holding`, `seals_after`, `seal_holding`), and the client keeps both. A
fence end is offered only as labelled weaker evidence and never in a custody receipt. No segment drop waits on
clients.

What the code keeps, checked against it:

- `CheckpointEvidence::Committed { genesis, batch_seal }` carries the writer's exact seal at `through`.
  `Checkpoint::verify_evidence` requires `batch_seal.last == through`, `batch_seal.chain == chain`, `commit >=
  through`, and a `SignKind::Batch` signature under `genesis.segment_key` (`contract/src/checkpoint.rs`). With
  HEADS-v1 that seal also names its batch `(previous_last, through]` and `previous`.
- `CheckpointEvidence::Sealed { genesis, fence_certificate }` carries **no** writer seal: only a keeper quorum's
  `SignedFenced` replies over `(E, chain)`.
- The successor genesis's `Predecessor::Segment { end, chain, fence, seal, .. }` carries the quorum fence
  certificate. It **also** carries `seal: Option<BatchSeal>`, the writer's seal at `E`: the fenced keepers' tip,
  bound by `Log::admit` (`src/log/genesis.rs`) to `seal.last == end`, `seal.chain == chain` and the writer
  key, and `None` only for an empty segment. **The code guarantees more than SEALREC-v1 relies on, under two
  caveats.** (1) That seal is the stored batch seal, and its `commit` field is usually below `end`. Its own
  signature proves `E` was a writer batch end with that chain, never that `E` was committed: committedness at `E`
  comes from the fence certificate alone. (2) It survives only while the successor genesis is reachable (the head,
  or the successor's keepers until that segment is in turn dropped). A head whose basis is a `Sealed` checkpoint
  keeps only the certificate. SEALREC-v1 therefore treats `E(S)` as fence-certified, and the link's seal is
  never a custody anchor.
- An arbitrary cut `c` with `previous_last < c < last` has no chain digest at `c` in any seal. After a drop, no
  keeper holds the records that would prove it. Only a receipt that captured the seal holding `c` before the drop
  proves which batch held `c`.

## Keeper tombstone retirement

The keeper retains a tombstone for a dropped or expired empty slot while the original Genesis could
still be admitted. The segment ID binds all 128 bits of the Genesis nonce. Its high 64 bits give the
Unix issue time in milliseconds and its low 64 bits are random. For an absent ID, a keeper accepts
this time only if it is newer than its durable retirement floor, younger than `D_SEG` (24 h), and
at most `MAX_WITNESS_STEP` (10 min) ahead of the keeper's wall clock. An idempotent retry to a live
slot uses the slot already held. Empty-slot expiry keeps its existing bound of at least `60 × q`.

When a tombstone's Genesis is `D_SEG` old or already below the floor, the keeper durably raises the
floor to at least that issue time and removes the tombstone. The two effects share a WAL record.
The floor also survives checkpoint and WAL pruning. An append to an absent ID returns local
`NotFound`. Replaying the original Genesis returns `Expired` even after a clock rollback or
restart. Changing the issue time changes the ID and invalidates the old segment's batch signatures
for it. A member that retains its fenced slot still refuses append, and any member of the fence
quorum that removed it cannot recreate it. Quorum intersection preserves the fenced end.
Collection advances with the keeper's wall clock and runs on a keeper timer, including when
clients are idle. A clock rollback can delay collection or Genesis admission, while the
durable floor keeps earlier retirements effective.

A client treats a member's `NotFound` as a missing slot. After an append that received no quorum
and encountered a missing slot, it reads that database's head and checks the named segment chain
or the head's sealed checkpoint. A verified fence for the old segment (including an archived
fence certificate when retained by the caller) supplies the retired end. The append is definitely
`Fenced` only if every member definitely refused the call. If the head still names the segment
or the reachable evidence does not settle it, the client retains the unknown outcome unless
another definite refusal settles the call. Resolving it uses the usual reseal and recovered-end
rule. A client never recreates a missing ID. This retirement rule leaves the SEALREC-v1 anchor
set unchanged.

The client's bounded cache admits a fence end only when a successful head CAS or a
head-chain observation has retired that writer epoch. Appends first read the register
and send only for its current Hot segment ID. Annex writes keep the ID. Eviction cannot
restore append authority. An append already in flight still meets the durable quorum
fence and the keepers' Genesis retirement floor.

## Continuation seal at a fenced end

**Verdict: UNSOUND as a `BatchSeal`.** Suppose `P` fences at a positive end `E` with certified chain `C_P`, and
successor `S` starts at `E + 1`. The proposed seal under `S`'s key has `previous_last = last = commit = E` and
`previous = chain = C_P`. A segment's own batch chain starts at `chain_base(segment.id)`. For `S`, that digest
is independent of `C_P` and generally differs from it.

- **Authority and trust.** A signer could derive the proposed tuple solely from the installed genesis's
  verified predecessor. For `Predecessor::Segment`, require the link's `id`, `base` and `members` to match
  `P`'s same-database genesis and require `S.base.0.checked_sub(1) == Some(end.0)`. Verify the certificate
  with `fence.admits(P, end, &chain, false, verifier)`, the quorum check in `Log::admit`. For a wake through
  `Predecessor::Checkpoint`, require the adopted same-database `Sealed` checkpoint to verify and have
  `through == S.base - 1`. A handover checkpoint earlier than `E` cannot supply that chain. The writer would
  check these bindings at adoption before installing the writer, then derive both seal digests from the verified
  `chain` when signing. A verifier would independently check the predecessor identity, scope, cut and quorum
  certificate, then require both digests to equal the certified chain and verify the signature under `S`'s
  genesis key. With those checks, the re-signature under the successor key adds no trust beyond the fence
  certificate the successor already relies on. Its intended benefit is a single format for verifiers.
- **Range and held state.** `law::seal_span_valid` admits this empty span at `S.base - 1`, but `seal_holds`
  holds for no position. Append requires a nonempty record list with the seal's exact range starting at or above
  `S.base`. Repair's `seal_covers` requires `last` within the new records and a matching held chain. Both exclude
  the proposed seal. In `keeper/src/core/append.rs`, Beacon checks `previous` and `chain` against held state.
  At genesis the held digest at `E` is `chain_base(S.id)`, so Beacon refuses `C_P` when they differ. Avoiding
  the keeper round trip leaves that disagreement intact. The seal must never establish coverage of a record at
  `E` or advance the keeper's held tip.
- **Uniqueness and H7.** Two proposed seals at `E` with different chains under `S`'s key are equivocation by
  the same-end arm of `law::seals_equivocate`. `reseal_admission` and `BatchSeal::reseals` likewise reject
  the mismatch. The same tests flag the proposed seal and `S`'s honest empty beacon, which both sign at `E`
  under the same key with different digests. Even if `S` skips the empty beacon, its honest first Append names
  `previous_last = E` and `previous = chain_base(S.id)`. Paired with the proposed seal, it is H7 evidence by
  the failed-link arm. An honest pair can therefore look exactly like a compromised writer's signed evidence.
- **RTDB Exact evidence.** `seal_evidence::verify` currently checks the signature and span, so it can return
  `VerifiedSeal` for this shape without checking any predecessor evidence. Exact validation additionally uses
  `holds(E)`, which is false. Making Exact accept a bare `last == E` would let an empty seal pass a record
  coverage check. It would also mistake the predecessor's chain for the parked cut's chain. With no new batch in
  `S`, `fence_recover` certifies `(E, chain_base(S.id))` and returns no tip seal. Park stores that certificate
  and digest in its `Sealed` checkpoint. Terminal from Cold carries over the parked basis and digest.

**Alternative.** Add a separately tagged fence-backed terminal evidence arm to RTDB's receipt, subject to a
change to H6 and SEALREC-v1 for this terminal case. Carry the `Sealed` checkpoint from the terminal decision's
basis and keep it with the decision for replay. In the new verification arm, require `Sealed` evidence, match
the checkpoint and its segment header to the receipt's database, require `(through, chain)` to equal the
terminal decision's `(end, chain)` and `through` to equal the receipt's cut, and run
`Checkpoint::verify_evidence` with trusted keeper identities. This checks distinct signed members, quorum
and the certified cut. At an empty successor's positive cut the checkpoint certifies the successor's own base
digest at `E`. The evidence proves an exact fence cut and confers no batch coverage. Terminality still comes
from the settled head. Keep `SealKind::Exact` batch validation and H7 for writer-signed batches.

## Equivocation reaches the writer

A keeper's `Equivocated { held }` is evidence that another holder of the segment writer key signed a seal that
disagrees with the writer's. The writer's caller (RTDB) receives that evidence and raises a key-compromise
incident. Nothing folds it into `Corrupted`.

- **Contract.** `Refusal::Equivocated { held: Option<Box<BatchSeal>>, sent: Box<BatchSeal> }` and
  `UnknownCause::Equivocated { held: Option<Box<BatchSeal>>, sent: Box<BatchSeal> }`. `sent` is the seal the
  writer sent. `held` is a member's evidence. The client keeps `held` only if it verifies under
  `genesis.segment_key` and `held.equivocates(&sent)` (H7), so a `Some(held)` is evidence on its own. It is
  `None` when no member gave such a seal (for example, the seal that would have been evidence was trimmed). The
  seals are boxed so that `Refusal` and `WriteError` stay small. `Unknown` and `UnknownCause` are therefore
  `Clone` and no longer `Copy`.
- **Mapping.** `refusal_error(refusal, sent)` (`src/log/mod.rs`) maps `SegRefusal::Equivocated { held }` to
  `Refusal::Equivocated { held, sent }` whenever the refused request carried a seal (Append, Beacon, Repair). A
  request without a seal (Genesis) cannot be refused `Equivocated`. If a keeper refuses one anyway, the client
  answers `Corrupted`. Reads never receive `Equivocated`. A seal read whose seals fail to link is `Corrupted`
  (H4), and the two seals are the evidence.
- **Append outcome.** A member that answers `Equivocated` stored nothing of the request, so it is not a member
  that may hold the batch. The rule is `law::append_equivocation(sent, any_held, any_equivocated)`, a companion
  of `law::append_outcome` that leaves `append_outcome` unchanged. It applies when no quorum acknowledged the
  batch:
  - no member may hold the batch (it was sent, and none accepted or went unanswered): the result is the
    definite `Refusal::Equivocated { held, sent }`. Every member refused, so no member stored anything of this
    call;
  - some other member accepted or never answered: the outcome cannot be definite. The result is
    `Unknown(Unknown { cause: UnknownCause::Equivocated { held, sent } })`. The caller still learns of the
    equivocation and can page, and nothing claims that the batch was not appended. `reseal` settles whether it
    landed, as for `UnknownCause::Append` (API-v1 §5.3).

  Equivocation is reported before `Fenced` and `Expired`. If a quorum acknowledged the batch, the append
  succeeded and returns `Ok`. The equivocating answer still compromises the writer, as below.
- **The writer's capability is compromised.** An `Equivocated` answer marks the writer `Fenced`. This holds for
  an append (before or after a quorum, `member_answer` maps it to `law::MemberAnswer::Fenced`) and for a beacon.
  Every later append on that writer then refuses the definite `Fenced` before anything is sent, as a withdrawn
  handle's would, and `needs_reseal()` is true. The caller reseals (fencing the segment and recovering `E`) or
  abandons the segment. A reseal installs a new segment under a new writer key, and the incident concerns the
  old key.
- **Positions may be occupied.** A definite `Equivocated` means only that this call stored nothing. Positions
  `(sent.previous_last, sent.last]` may already hold the other key holder's records, which `held` signs. A
  duplicate Append is refused this way precisely because the members already hold its records under another
  seal. `reseal`'s recovered `E` shows what the segment holds.
- **Test shapes.** `MemoryKeepers::forge_appends(segment, signer, keepers)` arms a second holder of the key (the
  integration tests take the key through `Log::writer_signer`, which exists only under the `testing` feature).
  It makes the chosen keepers hold the next batch's records under split seals, so those keepers refuse the
  writer's own seal. The reference `MemoryLogWorld::forge_resign(segment)` gives the definite case. In
  `FaultLog`, an injected `Append` fault that reports equivocation compromises the wrapped writer in the same
  way. The conformance check `a_forged_resign_is_a_definite_equivocation` runs over both logs, through the new
  required `LogHarness::forge_resign`.

Proof task: `HEADS-equivocation-reaches-writer` (`verification/PROOF-TASKS.md`).

## Recovery bound after equivocation

After a definite or unknown equivocation with `held: Some(held)`, RTDB calls
`SegmentReads::recovery_bound(segment, &held)` on the affected segment. It returns `RecoveryBound { through, seal }`
with `through = held.last` and the supplied seal. RTDB verifies the replay against `seal.chain`, stops at the
inclusive cut, and quarantines records above it even when the ordinary fence recovers a later end. With no
held seal or no verified bound, the incident remains quarantined for review.

Each keeper in a quorum must independently show the complete chain through the held batch. Recovery uses the
ciphertext seal pages shared by `seals_after` and `seal_holding`, starting at `genesis.base - 1` with
`chain_base(segment.id)`. It checks each signature and ciphertext chain digest and both link fields within and
across pages. The last stored seal must match the held seal's span and both digests. A re-signature with a
different `commit` can still name that same batch. This read uses quorum support for the chain itself and
leaves fencing and quarantine to RTDB.

An invalid signature or span, or a quorum whose chains conflict with the held seal, gives `Corrupted`.
`Unreachable` covers insufficient corroboration, including a held seal that only one keeper can show.
A quorum that has trimmed the genesis prefix gives `Trimmed { base }`. A dropped segment gives `Punctured`.
The pure law can extend a verified checkpoint tip. The `SegmentReads` method uses the segment's genesis as its anchor
and requires the prefix from there.

## Keeper pool change feed

`PoolFeed::advances` supplies original writer seals for held batches and commit advances. Each page supplies
the genesis needed to check the segment key and the signed span. A feed cursor measures delivery from
one keeper; a per-database seal cursor measures history. Within a segment, the consumer checks
`previous_last` and `previous` against its saved batch end, or checks an exact re-signature with a higher
commit. Across segments it checks the authorized successor and its predecessor evidence. A valid
signature alone can accompany an out-of-order commit observation on a lagging keeper. A retired
cursor requires a head-feed reread for its interval. Missing links require the H4 read or archive
evidence. The feed never changes the quorum rules for a
committed cut. See [SCALE-v1](SCALE-v1.md#pool-change-feed-keeper-side).

## Split ending

Bijection SC-SCALE-9 can close a source database with
`Heads::seal(db, expected, Next::End(Ending::Split { successors, expected_end }))`.
The ordered `Vec<(DbRef, Digest32)>` records zero to `MAX_SPLIT_SUCCESSORS = 16` successors. Each
pair holds the successor reference and an opaque, host-supplied 32-byte filter digest. The head
register stores only the refs and digests for a split. RTDB owns filter storage, digest derivation
and salting, and the children’s lifecycle. Successor database identities (cell and database id)
must be distinct from one another and from the parent, regardless of pool placement or digest.
The sealer checks the list before any keeper fence. A list over the limit gives
`Definite(TooLarge { max })`. A duplicate or self-reference gives `Definite(InvalidBasis)`.

Like a terminal seal, a hot split fences a quorum and recovers its cut. A parked split uses the
stored cut and carries forward its root, basis and masking position. Either form settles only at
`expected_end`, with `EndMismatch { actual }` on a mismatch. A successful CAS records
`Head::End { cause: EndCause::Split { successors }, .. }` and returns `Sealed::Settled`.
The hot form has no root and carries a sealed checkpoint with the final segment header and fence
certificate. `Head::split_segment()` returns that header. Feeds can retrieve the full genesis from
its members. An inclusion proof for an earlier segment starts its walk with the matching final
genesis, and records past the sealed end are refused. A parked split follows its existing root basis.

A split is irrevocable. Once observed, `Heads::seal` returns `Definite(Ended { current })` even with
a stale expected version. `Writer::append` and `Maintenance::fence` check the source head before
sending to keepers, including on a node that did not seal it. `Writer::reseal` returns `Ended` without
a writer. Failure to read the head refuses the write before any keeper request. A call already in
flight can overlap the split. Quorum fencing bounds its effects and existing ambiguous append
outcomes still apply.

For `Unknown(Register)`, re-read the head and apply `Ending::settled_by`. It compares the final
position and the complete ordered list of refs and filter digests. If the head is still at the
expected version, retry the same split. A hot fence without a quorum follows terminal
`Unknown(Keepers)` handling. The split creates no segment and deletes no keys.

The digest encoding ships in contract 0.5.0 with `LOG_FORMAT = 20` and head tag
`logkeeper/head/v20\0`. Cause tag 4 is followed by a count byte and ordered pairs of canonical
`DbRef` and 32 digest bytes. Earlier head values, including the length-prefixed plaintext filter
encoding, are refused as `FormatUnsupported`.

See [API-v1](API-v1.md#3-the-transition-table-lawtransition) for transition and outcome rows and
[the RTDB delta](../CRATE-GRAPH.md#split-ending-delta) for integration names.

## Head annex

`HeadReads::head` and `HeadReads::heads` return `Versioned<Head> { value, version, annex }`.
The annex is an opaque `Bytes` value owned by the host. Logkeeper stores and compares the
bytes without interpreting them. Create and adopt start a new register with an empty annex.
Every seal carries forward the annex of the exact register version it replaces, including
roll, park, wake, re-root and every ending.

`Heads::set_annex(db, expected, annex) -> WriteResult<Versioned<Head>>` is a register CAS
on a Hot or Cold head. It preserves the entire `Head`, including the segment, checkpoint
and cut, and advances the register version by one even when the bytes are unchanged. Pass
an empty value to clear it. A value larger than `MAX_HEAD_ANNEX = 256` bytes is refused as
`Definite(TooLarge { max: MAX_HEAD_ANNEX })`. A stale version gives `Definite(HeadMoved { current })`.
An observed End always gives `Definite(Ended { current })`, including with a stale version.
The operation takes no keeper action and is **never a lifecycle event**. Hosts must never
publish a feed entry for an annex-only CAS.

The two writes share one ordering. If the annex CAS wins before an in-flight seal's CAS,
the seal re-reads and retries from the newer version when only the annex changed. The retry
carries the newer bytes. A Hot installation prepared on the losing attempt follows the
usual lost-CAS cleanup. The retry prepares its key against the new expected version.
If the seal wins first, the annex write sees `HeadMoved` or `Ended`. On `HeadMoved`, the
host can check the returned state and retry the annex CAS at that version if the update
is still valid. Each retry uses the whole new observation as its basis.

If a seal first reads the register after an annex CAS has already made its supplied
`expected` stale, the caller can compare the observation that supplied `expected` with
the returned `HeadMoved.current` using `Versioned<Head>::differs_only_by_annex(&self, other)`.
True means they have different versions and the same open `Head`. This includes writes of
identical bytes and changes that were later reversed. Compare observations from the same
register and retry the same seal at the newer version. A different head requires the
normal lifecycle conflict handling.

On `Unknown(Register)`, re-read with `HeadReads::head`. An annex update is settled when the
head carries the requested bytes. The client can resolve its own ambiguous put when it
observes those bytes at a version newer than the expected one. If another operation has
superseded the bytes, use the new observation to decide whether to attempt a new CAS.
For a seal, if the original head is still present and only the annex version advanced,
retry the seal at that version. The stored seal nonce survives annex writes, so a seal that
won before its reply was lost can still settle from its nonce if the lifecycle state has
since only seen annex writes.

A host deriving its writer epoch from the version at which a Hot seal installed the
writer keeps that installation version for the life of that writer. An annex CAS leaves
the writer, segment and epoch unchanged. Even when a later annex write is visible while
recovering an ambiguous Hot seal, `Sealed::Hot.head.version` is the installation version.

The annex shipped in contract 0.4.0. After the encoded head state, a mandatory
big-endian `u32` gives the length of the annex bytes that follow. Older head
values and out-of-bounds annex fields are refused as
`FormatUnsupported`. See [the RTDB delta](../CRATE-GRAPH.md#head-annex-delta).

## H10. Equivocation of `previous_last`

`previous_last` is signed, so two seals at one `last` with different `previous_last` equivocate (H7).

## Laws (pure, in `law`, Verus-shaped)

| Law | Function |
|---|---|
| H1 span | `seal_span_valid(previous_last, last, empty)` |
| H2 admission | `previous_admission(held, matches) -> PreviousAdmission { Admit, Equivocation, NotYet }` |
| H2 contiguity | `previous_held(base, accepted, at, len)`: `held_prefix(accepted, at, len) is Some && base <= at ==> previous_held` |
| H4 link | `seal_link(prev_last, last, previous_last, linked)` |
| H7 equivocation | `seals_equivocate(a, b, same_previous, same_chain, b_follows_a, a_follows_b)` over `SealSpan` |
| H1 reseal | `reseal_admission(held_previous_last, sent_previous_last, same_previous, same_chain) -> ResealAdmission { Admit, Equivocation }`: `seals_equivocate`'s same-end case |
| H8, H9 holding | `seal_holds(previous_last, last, at)` |
| Equivocation reaches the writer | `append_equivocation(sent, any_held, any_equivocated) -> EquivocationReport { NotSeen, Definite, Unknown }` |
| Recovery bound after equivocation | `recovery_bound(verified_through, held: SealSpan, linked) -> Option<u64>` |
| Annex self-transition | `transition(head, NextShape::SetAnnex, Recovered::NotRun)` gives `Transition::KeepHead` for Hot or Cold and `Ended` for End |

Proof tasks: `HEADS-H2-previous-admission`, `HEADS-H4-seal-link`, `HEADS-H7-equivocation`, `HEADS-lean-batch-payload`,
`HEADS-reverify-seal-areas`, `HEADS-H8-reseal-keeps-previous`, `HEADS-recovery-bound` and `HEAD-ANNEX-transition`
(`verification/PROOF-TASKS.md`).

## RTDB delta

See `docs/CRATE-GRAPH.md` §10.9 "HEADS-v1 delta".
