# Keeper frame

The harness imports the [production layout](../../../src/stream/kwire/layout.rs)
of the keeper wire's frames (`LKW1`, length and CRC32, continuation
fragments). Verus proves that `take` splits a fixed field off exactly, and
that a frame whose declared length differs from its size, or whose stored
checksum differs from the computed one, is rejected.

Rust tests (`src/stream/kwire/tests.rs`) check the composition: canonical
bytes, every torn prefix and every single-bit change, retired tags, and
continuation frames.

The rev-3 Accept header and entry layout, and their Lean link, were deleted
with the kernel keeper (phase 2). The controls accept any checksum and a
short length.

```sh
python3 verification/verus/run.py --verus "$LK_TOOLS/verus" stream_frame
```
