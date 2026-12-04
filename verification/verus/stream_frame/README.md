# Keeper frame

The harness imports the [production layout](../../../proto/src/kwire/layout.rs)
of the keeper wire's frames, in the `logkeeper-proto` crate (`LKW1`, length and CRC32, continuation
fragments). Verus proves that `take` splits a fixed field off exactly, and
that a frame whose declared length differs from its size, or whose stored
checksum differs from the computed one, is rejected.

Rust tests check the composition: `proto/src/kwire/tests.rs` canonical
bytes, every torn prefix and every single-bit change, retired tags, and a
message split into continuation frames and reassembled; `net/src/kwire.rs`
the same continuation frames read and written on a stream.

The rev-3 Accept header and entry layout, and their Lean link, were deleted
with the kernel keeper (phase 2). The controls accept any checksum and a
short length.

```sh
python3 verification/verus/run.py --verus "$LK_TOOLS/verus" stream_frame
```
