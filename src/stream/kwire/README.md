# Kernel wire format

A network message is a big-endian u32 length, the four bytes `LKW1`, one
request or reply body, and a big-endian CRC32 of the version and body. The
length counts everything after itself. A physical frame occupies at most
64 MiB. The decoder checks length, version, checksum, tags and complete
consumption. This catches torn frames and checksum mismatches. CRC32 detects
single-bit errors. The transport authenticates network peers with mTLS.

Words are big-endian. A byte string or sequence begins with a u32 byte length
or item count, respectively. Optional fields start with a byte, 0 for absent
and 1 for present. Booleans use the same two bytes. Text fields are UTF-8.

| Request tags | Reply tags |
| --- | --- |
| 1 Join, 2 Promise, 3 Accept | 0x80 Joined, 0x81 Promised, 0x82 Accepted |
| 4 Fetch, 5 Trim, 6 Observe | 0x83 Entries, 0x84 Trimmed, 0x85 Observed |
| 8 Stamp, 9 List, 10 Enrollment | 0x86 Fenced, 0x87 Active, 0x88 Unauthorized, 0x89 NotMember |
| 11 Read, 12 Chain, 13 Leaves, 14 Path | 0x8a Expired, 0x8b Gone, 0x8c Conflict, 0x8d InvalidLink, 0x8e Ended, 0x8f Busy |
| 15 RaiseCreateFloor, 16 Forget | 0xa0 Stamp, 0xa1 Listed, 0xa2 Enrollment, 0xa3 Records, 0xa4 Chain, 0xa5 Leaves, 0xa6 Path, 0xa7 Refused, 0xa8 Floor, 0xa9 Forgot |

Tag 7 is unused. The ALPN is `logkeeper/kernel/2`; there is no older
version on the wire.

Observed ends with the count (u64) of its links that lie in the committed
prefix. Join carries only the genesis. RaiseCreateFloor carries the floor (u64).
Forget carries the stream ID. Floor carries the keeper's `create_floor`
(u64). Forgot carries the leaves cut (u64) and a segment-forgotten boolean.

No request carries the caller's identity as proof. The keeper derives the
caller (key digest, role, cell, pool, journal) from the authenticated mTLS
peer and refuses a ballot whose identity differs from the caller's key.

Kernel requests put the stream ID immediately after the tag. Promise carries
the ballot and a guard byte, 0 for None or 1 followed by Quiet milliseconds
(u64). Kernel replies
end with the shell's sequence of one-share certificates from the durable
round. The wire uses length-prefixed history encodings for certificates
and certified links. The history layer verifies their contents.

## Continuations

A larger message uses successive physical frames with tag 0xff. After the
tag, each fragment carries the full logical length (u64), the fragment's starting byte offset
(u64), and the logical body's CRC32 (u32). Every fragment except the last fills
its physical frame. Offsets start at zero and follow the received payload
lengths. The receiver checks the physical CRCs, each fragment's bounds and
offset, the common length and CRC, and the final CRC before decoding one
logical body. A torn transfer produces no request or reply.

Use `codec::{write_request,read_request,write_reply,read_reply}` on the
authenticated stream. The synchronous encode and decode helpers handle one
physical frame. The raw WAL functions share the body encoding, and the WAL
owns fragmentation, integrity checking, and atomic replay of that body.

## Accept

The header starts with tag 3 and the 16-byte stream ID. It contains epoch
(u64), identity (32 bytes), proposal (u128), tenure (0 Writer, 1 Custody),
start (u64), cut (u64), floor (u64), and the entry count (u32).

Each entry has a tag, a u32 length, and that many bytes. Tag 1 holds the
original payload, tag 2 holds exactly one 32-byte leaf digest, and tag 3
holds a kernel link. A link contains epoch (u64), record position (u64),
and kind (1 Seal, 2 Extend, 3 End). Seal adds proposal and tenure.
Extend adds the successor's genesis as a length-prefixed canonical history
encoding. End has no additional fields.

The entries are followed by the optional shell attachment, a head certificate
and link proofs. Replay checks the WAL envelope's integrity and stream
before applying the same kernel request decoded from the network. The keeper
shell stores the optional attachment.
