# Append wire encoding and replay

The [WAL emitter](../../../src/stream/codec/append_write.rs) takes the fields directly from `Request::Append` and writes them into the final request buffer behind its identity prefix.
It borrows each ordinary record from the request in entry and record order, emits its original span with the canonical length, and checks the written byte count for every parent message.
Zero fixed64 values use the protobuf default representation.
Each length emitted by the checked encoder recovers its original value in the checked decoder.
The measured sizes of fixed64 and length-delimited fields equal their emitted sizes.

The [production replay decoder](../../../src/stream/codec/append_replay.rs) reads the canonical Append shape written to the WAL by the local encoder.
Both whole and continued WAL entries use it.
It preserves the exact stream bytes, decodes the epoch and positions as little-endian fixed64 fields, and takes each ordinary record from its length-delimited span in order.
The enclosing request and each record run must be consumed completely.
The decoder reads bounded `Buf` views of nested fields so it can retain the original record owners when a record fits in one buffer chunk.

The Verus harness imports the [production primitives](../../../src/stream/codec/append_wire.rs) for the stream and request prefix, canonical base-128 lengths, fixed64 fields, payload emission and complete body length.
The [WAL byte proof](../stream_wal/README.md) checks the shared big-endian stream conversion and proves the stream bytes in an Append match the fragment header for the same ID.
The [Lean links](../../link/README.md) project the registered writer schema and the actual WAL writer and reader, including the domain field bindings and the repeated entry and record loops.
The projection checks the source-level wiring. The byte proof assumes that `Bytes` borrowing and `Buf` operations supply the indicated original spans across all fragments.
The asynchronous transport and nested timed records, links and certificates still use the existing protobuf and domain decoders.

```sh
BIJECTION_LOCAL_EXECUTION=owner-authorized python3 verification/verus/run.py --verus "$VERUS" stream_append_wire stream_wal
BIJECTION_LOCAL_EXECUTION=owner-authorized python3 verification/link/run.py
```
