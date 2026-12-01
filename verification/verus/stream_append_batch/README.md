# Exact append batch coverage

The harness imports the [shipped batch checks](../../../src/stream/writer/batch.rs).
[`Active::append_batch`](../../../src/stream/writer/append.rs) records each completion at the position used for admission, or each quorum-published retry at the start and length of the exact request slice.
It advances coverage in submission order and returns the tail only after the whole request has completed.
Retries use the checked run comparison with `Entry::eq` before publishing a retained overlap.
Fresh appends use the existing publication waiters and require no extra keeper request.

The checked batch uses an exclusive end and returns its predecessor as the acknowledgement.
It accepts a span only at the next uncovered position, with a matching inclusive tail, within the submitted interval.
The checked run comparison requires the same length and the same entry at every index, under the explicit premise that the supplied equality predicate implements entry equality.
The payload law composes each confirmed span's exact agreement with a single immutable history to establish that every requested payload appears at its assigned position.
For a retry this is the ordered-byte condition in [section 6.1](../../target-journal.md#61-contract) and the per-position equality used by [`StreamJournal.appendAt`](../../lean/Logkeeper/StreamJournal.lean).

The asynchronous adapter supplies the exact positioned inputs to these checks.
Fresh evidence depends on the proposer attaching each waiter to the immutable pending entry for the position, the stream and epoch's distinct keeper lanes publishing a durable prefix, and reseal retaining that exact entry when it completes a waiter.
Retry evidence depends on authentic, position-faithful `Recover` replies and exact `Entry::eq` on their contents.
The proof does not verify Tokio delivery, keeper WAL persistence, the transport, or the sync and reseal protocol.

Run the checked area and its seven source mutations with the [repository runner](../README.md).

```sh
BIJECTION_LOCAL_EXECUTION=owner-authorized python3 verification/verus/run.py --verus "$VERUS" stream_append_batch
```
