# Accept wire layout

The harness imports the [production layout](../../../src/stream/kwire/layout.rs)
that the network and WAL codecs call. Verus proves that the Accept header
preserves the full stream ID and ballot, entry start, cut, floor and count.
It proves that each bounded entry preserves its tag and bytes, and that
the decoder consumes the length field and exactly the indicated body.
The leaf tag requires a 32-byte digest. The frame checks reject a mismatched
length or checksum.

`measured_scalar_size_matches_emission` and `measured_record_size_matches_emission`
cover the production capacity checks. They tie the network and WAL encoder's
scalar width and length-prefixed record measurement to the bytes actually emitted.

The [typed codec](../../../src/stream/kwire/codec.rs) takes the header
fields and entries directly from `KRequest::Accept`. Its live and WAL
decoders use the same body parser. Rust tests check the composition with
the entry count and the shell attachment, including a fixed byte fixture,
every torn prefix and every single-bit change in representative frames. Rust
also checks that continuation frames yield one complete Accept or Fetch reply.
The WAL supplies its own checksum and checked stream routing.

The [Lean equivalence](../../link/areas/stream_accept_wire/Equivalences.lean)
links the fixed-field widths, request tag and entry tags to
`StreamWAL.acceptLayout`. The Verus controls write a wrong request tag,
decode the cut as the floor, admit variable-sized leaves, and undercount
scalar and record widths. The link controls independently change the
Verus request tag and the Lean floor width.

```sh
~/code/lk-kernel-wave/heavy.sh python3 verification/verus/run.py --verus "$LK_TOOLS/verus" stream_accept_wire
~/code/lk-kernel-wave/heavy.sh python3 verification/link/run.py
```
