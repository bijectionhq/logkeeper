# Keeper transport format 3

Each authenticated TLS 1.3 connection negotiates `logkeeper/kernel/3` and
carries HTTP/2. Each call opens a POST stream to `/segment`. Request and
successful response headers carry one `content-length`. DATA carries the
canonical `SegRequest` or `SegReply` bytes from `logkeeper_proto::wire`.
The receiver checks the exact length and the segment codec checks its version
and fields. HTTP/2 correlates replies by stream ID and controls DATA flow at
both the stream and connection levels.

The keeper derives the caller once from the mTLS peer certificate. All streams
on that connection use the same caller. Each request still passes the segment
authorization rules before execution.

Format 3 requires a coordinated keeper and node rollout. Format 2 fails ALPN
negotiation. The standalone `logkeeper_proto::kwire` frame codec remains
available for byte-level tooling.

See [SCALE-v1](../../../docs/endgame/SCALE-v1.md#s14-multiplexed-keeper-transport)
for byte admission, connection lifetime and pool selection.
