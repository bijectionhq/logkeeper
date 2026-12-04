# HEADS-v1: writer-signed heads where equivocation is evident

Status: requested by RTDB's storage session (RTDB `90013ed2c6`, `71d54bd520` already code against it) for
Bijection's rollback-trust feature; approved by the design partner 2026-12-04 with the binding conditions in H5 to
H7. Built (unverified): written and landed, nothing compiled, run or proved until the final pass
(`VERIFY-DEBT.md` § HEADS-v1; `docs/endgame/TRACE.md` § HEADS-v1).

## Goal

A consumer that remembers one writer seal of a segment can later tell, from seals alone, whether the history it is
shown extends the one it saw. Each seal names the chain digest at the previous batch end, so the seals of a segment
form a hash chain under the writer key. Two seals signed by the same writer key that disagree about one position
are evidence of equivocation that anyone can check without the records.

## H1. Seal hash chain (normative)

- `BatchSeal` gains `previous: Digest32`: the chain digest at the previous batch end in the segment, or
  `chain_base(segment)` for the segment's first batch. A beacon of a segment with no batch yet (`last = base - 1`)
  carries `previous = chain = chain_base(segment)`.
- Signed payload (`SignKind::Batch`): `segment u128 ‖ last u64 ‖ previous 32 ‖ chain 32 ‖ commit u64` (88 bytes).
- Canonical encoding (`BatchSeal::put`, `BatchSeal::read`, `decode`): `last ‖ previous ‖ chain ‖ commit ‖
  signature`; `BATCH_SEAL_BYTES = 8 + 32 + 32 + 8 + 64 = 144`.
- `BatchSeal::sign_batch(signer, segment, last, previous, chain, commit)`; `logkeeper::sign_seal` likewise.
- Re-signing a batch end (a beacon, `Writer::committed_seal`, `Writer::checkpoint`, a predecessor's committed
  seal) keeps that batch's `previous`: the writer's batch ends record `(last, previous, chain)`.
- Hard cutover, nothing deployed: the `SignKind::Batch` context becomes `logkeeper/batch/v2\0`, the segment wire
  and WAL byte `VERSION` becomes `0xEE`, `LOG_FORMAT` becomes 15 and `HEAD_TAG` `logkeeper/head/v15\0` (head
  values and geneses carry seals inside predecessor links and checkpoints). Every older value is refused.

## H2. Keeper admission of `previous` (normative)

A keeper checks an Append, Beacon or Repair seal's `previous` against its own chain at the batch's `at - 1`
(`law::previous_admission`):

| The keeper holds its chain at `at - 1` | `previous` equals it | Answer |
|---|---|---|
| yes | yes | admit (as before) |
| yes | no | **definite** refusal `SegRefusal::Equivocated { held }`, nothing stored |
| no | — | not definite: no refusal from this check (see below) |

Where `at - 1` comes from, per request:

- **Append:** `at` is in the request. The append is first checked for position (`law::held_prefix`): a batch past
  `accepted + 1` is refused `Gap { accepted }`, the existing retryable "not yet". So once the position check
  passes, `at - 1 <= accepted`: **a contiguous append never lacks `at - 1` above its base**
  (`law::previous_held` states it and its `ensures` asserts it, with `law::held_prefix`). Below the trim base
  (`at - 1 < base - 1`) the keeper no longer holds the chain there. A duplicate batch it already holds in full is
  answered `Accepted` and its seal is not noted. A batch with new records that starts below `base` cannot occur: trim
  stops at a batch end at or below `accepted`. If it does occur, the keeper answers `Gap { accepted }`, which is
  retryable and never definite.
- **Beacon:** if the keeper holds a seal ending at `seal.last`, that seal's `previous` (itself admitted against
  the chain at that batch's `at - 1`) is the chain at `at - 1`. Equivocation is also decided by
  `law::seals_equivocate`, so a different `chain` at the same `last` is refused too. A beacon of an empty segment
  (`last = genesis.base - 1`) must carry `chain_base`. Otherwise the keeper does not hold the batch yet (a lagging
  keeper): it notes the commit index as before and answers its `State`, the not-yet answer. That is never a
  refusal.
- **Repair:** new records start at `accepted + 1`, a batch end of this keeper. The seals that cover the records
  (chain matches, `law::seal_covers`) are taken in ascending `last`. The first must carry `previous =` the chain at
  `accepted`, and each later one the chain at the previous covering seal's `last`.

`SegRefusal::Equivocated { held: Option<BatchSeal> }` (wire code 18, followed by an optional seal) is the evidence
the keeper has. `held` is its own writer seal at the same `last` if it holds one, else the seal of the batch ending
at `at - 1` (`chain` there is what `previous` should have been), else `None` (that seal was trimmed). The requester
holds the other signed payload, the seal it sent. Both verify under `genesis.segment_key`. The client maps
`Equivocated` to `Refusal::Corrupted` (definite), and a writer that receives it is broken: equivocation means two
holders of the writer key, and the segment must be resealed.

## H3. `Reads::latest_seal`

`fn latest_seal(&self, segment: &SegmentRef) -> BoxFuture<ReadResult<Option<BatchSeal>>>`: one query round of the
segment's members, the same quorum rule as `query`. The answer is the verified writer seal (`genesis.segment_key`,
`SignKind::Batch`) with the highest `last` at or below the quorum's committed position (`Query::commit`, capped at
`target`), taken from the responders' `SegState::{tip, signed}`. When the quorum is all unfenced and `commit >=
target`, that is the seal at `target`. `None` when no responder holds a record (an empty segment). If records are
held but no responder carries a verifying seal at or below the committed position, the answer is `Corrupted`. It
never fences, never seals, and writes nothing. Refusals are `query`'s (`NotInScope`, `NotFound`, `Unreachable`).

## H4. `Reads::seals_after`

`fn seals_after(&self, segment: &SegmentRef, after: Lsn, max: usize) -> BoxFuture<ReadResult<Vec<BatchSeal>>>`: the
seals of batches ending in `(after, committed]`, ascending by `last`, at most `max`, from one keeper `Read` (the
next member is asked only if one does not answer). `committed` is `read`'s: the recorded end of a sealed segment,
else the query's `commit`. `SegReply::Records` already carries the seals of batches ending within the page.

- Each seal verifies under `genesis.segment_key`, and its `chain` equals the chain the page's records reach at
  `last`. A keeper therefore cannot serve a seal of other records.
- Links: `seal[i].previous == seal[i - 1].chain` (`law::seal_link`). A failed link between two verifying seals is
  `Corrupted`: it is equivocation evidence.
- `after + 1` below the keeper's base is `Trimmed { base }`. An empty answer means no batch ends in
  `(after, committed]`, or `max == 0`.
- Paging: call again with `after = ` the last seal's `last`. Then the next page's first seal must carry
  `previous ==` that seal's `chain`.
- The exact seal at a committed batch end `T` is `seals_after(segment, T - 1, 1)`, available while `T >= base`
  (H6).

## H5. `Reads::heads`

`fn heads(&self, dbs: &[DbRef]) -> BoxFuture<Vec<ReadResult<Option<Versioned<Head>>>>>`: a default
method that calls `head` for each database, at most `HEADS_CONCURRENCY = 32` at once, with answers in input order.
It is additive: no implementation must override it.

## H6. Exact-batch anchoring (design partner's condition 2)

Custody consequences carry the seal of the exact batch they cut, never a covering tip seal: erase and revocation
receipts, terminal and fork cuts. That seal comes from `Writer::committed_seal(T)`, `Writer::checkpoint`, or
`seals_after(T - 1, 1)` while `T` is above the trim base. `committed_seal`, `Checkpoint::committed_from`,
`CheckpointEvidence::Committed`, `Predecessor::Segment.seal`, `RootBasis`, the history proof codec and the keeper WAL
all serialise the 144-byte seal. A seal at `T` re-signed by the writer keeps `T`'s batch `previous`. A conformance
case (`seals_after_serves_the_exact_seal_at_a_cut`) checks that the seal `seals_after` serves at `T` and
`committed_seal(T)` agree on `last`, `previous` and `chain`.

## H7. Equivocation is evident from two seals (design partner's condition 3)

`law::seals_equivocate(a_last, b_last, same_previous, same_chain) -> bool`: two seals of one segment, both verifying
under its writer key, equivocate iff `a_last == b_last && !(same_previous && same_chain)`. A re-signature with a
different `commit` is not equivocation. `BatchSeal::equivocates(&self, other)` computes the two equalities. It
answers only for seals of the same segment that both verified under its key, and the caller checks both. No records
and no keeper are needed.

## Laws (pure, in `law`, Verus-shaped)

| Law | Function |
|---|---|
| H2 admission | `previous_admission(held, matches) -> PreviousAdmission { Admit, Equivocation, NotYet }` |
| H2 contiguity | `previous_held(base, accepted, at)`, with `held_prefix(accepted, at, len).is_some() && at >= base ==> previous_held` |
| H4 link | `seal_link(prev_last, last, linked)` |
| H7 equivocation | `seals_equivocate(a_last, b_last, same_previous, same_chain)` |

Proof tasks: `HEADS-H2-previous-admission`, `HEADS-H4-seal-link`, `HEADS-H7-equivocation`, `HEADS-lean-batch-payload`,
and `HEADS-reverify-seal-areas` (`docs/endgame/PROOF-TASKS.md`).

## RTDB delta

See `docs/CRATE-GRAPH.md` §10.9 "HEADS-v1 delta".
