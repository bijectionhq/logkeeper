# Segment wire framing (`kwire`)

`kwire` frames segment RPC requests and replies over mutually authenticated
TLS 1.3 (ALPN `logkeeper/kernel/2`).

## Physical frames

Each physical frame carries:

| Field | Size | Encoding |
| --- | --- | --- |
| `length` | 4 bytes | Big-endian `u32`, bytes following `length` |
| `version` | 1 byte | `VERSION = 2` (older versions are refused) |
| `crc32` | 4 bytes | IEEE CRC-32 of `version ‖ body` |
| `body` | `length - 5` bytes | Tag byte followed by canonical payload |

- Maximum physical frame size: 64 MiB.
- Every decoder checks length, version, CRC-32, tag, and exact consumption.
- All retired rev-3 kernel tags are refused (`InvalidData`).

## Live tags

- `0x20` (`SEGMENT_REQUEST`): length-prefixed canonical `SegRequest` bytes
  encoded by `logkeeper_proto::wire` (`wire::VERSION = 0xEF`).
- `0xa0` (`SEGMENT_REPLY`): length-prefixed canonical `SegReply` bytes
  encoded by `logkeeper_proto::wire` (`wire::VERSION = 0xEF`).
- `0xff` (`CONTINUATION`): fragments a logical message exceeding one physical
  frame. Each fragment carries `total_len (u64) ‖ offset (u64) ‖ logical_crc32 (u32) ‖ chunk`.
  The receiver verifies bounds, contiguous offsets, common length/CRC, and final
  logical CRC before decoding the reassembled body.

## Authentication

No wire message carries the caller's identity as proof. The keeper derives
`Caller` (SPKI key digest, node UUID, cell, pool, role) from the authenticated
mTLS peer certificate once per connection.

This crate (`logkeeper-proto`) holds the pure encoding, all named at
`logkeeper_proto::kwire`: the codec for one message (`encode_request`,
`decode_reply`, ...) and the frame layer (`physical_frames`, `Decoder`,
`assemble`). `logkeeper-net` reads and writes them on the authenticated TLS
stream (crate-private), behind `logkeeper_net::{Transport, connect,
serve_connection}`.
