# Exact WAL entry reconstruction

The proof uses the [production fragment and replay decisions](../../../src/stream/keeper/wal_replay.rs).
[`Engine::round`](../../../src/stream/keeper/mod.rs) uses the checked end to cut the next nonempty span from the same encoded request, and keeps the remaining offset with the request.
The source-span law extends an exact consumed prefix using the selected contiguous bytes.

[`wal::replay`](../../../src/stream/keeper/wal.rs) holds pending fragments under their checked frame stream.
A first fragment opens a vacant entry, a middle fragment extends it, and a last fragment removes and decodes that entry after appending its bytes.
A whole fragment decodes only on a vacant stream, and only a continuation marker at the beginning of a segment preserves pending entries across a rollover.
The fragmented reader uses the checked chunk length and prefix copy to consume just the requested bytes.
The byte proof checks consecutive copy steps across fragment boundaries.
It assumes the queue holds the original slices in order, and that `Bytes::split_to`, `Bytes::advance`, and the `Buf` methods expose and consume the same bytes.

Replay checks the decoded stream against the fragment owner and accepts persisted identity only for a Seal.
[`Stream::apply`](../../../src/stream/keeper/state.rs) stores each new record using the decoded epoch, payload and assigned LSN.
The push checks the exact successor and reserves the final representable position for the retained floor.
The [Lean links](../../link/README.md) check the route and successor rules.
The successor rule supplies the exact-position premise of `StreamJournal.append_is_conditional_and_idempotent`.

The existing protobuf request codec remains the boundary between the reconstructed bytes and the decoded epoch, entries and position.
The code uses the admitted request on the live path and the decoded request on replay.
The proof assumes replay starts from a coherent retained image and the existing keeper admission treated any overlap as an exact retry.

```sh
BIJECTION_LOCAL_EXECUTION=owner-authorized python3 verification/verus/run.py --verus "$VERUS" stream_wal_replay
BIJECTION_LOCAL_EXECUTION=owner-authorized python3 verification/link/run.py
```
