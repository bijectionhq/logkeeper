# Stream WAL proofs

The harness imports the production WAL frame, checkpoint and extent codecs.
It also verifies the [durable-end codec](../../../src/stream/keeper/wal_bytes.rs) used by the normal writer, the scheduled test writer and recovery.
The marker round trip binds its segment sequence and exact byte offset under the existing CRC-32 contract.
The checked round arithmetic computes the end from the prior end and the serialized frame length within the segment cap.
The recovery guard permits an unpublished suffix only on the newest segment, and replay takes only the checked prefix.

The [Lean link](../../link/README.md) connects the recovery guard and the source order of writing, syncing, publishing the marker and releasing ordinary replies.
It assumes the existing keeper round supplies the same framed bytes to the writer, successful file and directory syncs persist the specified bytes and names, and rename replaces the marker atomically.
The framed request codec, short-write continuation, physical storage behavior and replay application are separate boundaries.

```sh
BIJECTION_LOCAL_EXECUTION=owner-authorized python3 verification/verus/run.py --verus "$VERUS" stream_wal
BIJECTION_LOCAL_EXECUTION=owner-authorized python3 verification/link/run.py
```
