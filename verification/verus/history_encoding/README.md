# Authenticated history encodings

The harness verifies the body codecs used by the public Rust history API.

| Production source | Checked layout |
| --- | --- |
| `history/src/attest/body.rs` | Fixed-width fields, big-endian integers, length-delimited bytes, and exact cursor advancement |
| `history/src/attest/messages.rs` | `Committed`, leaf, and signed round bodies |
| `history/src/attest/fields.rs` | Params, members, zones, genesis, links, anchor, and roster records |
| `history/src/attest/paths.rs` | Counted Merkle paths |
| `history/src/attest/transport.rs` | Shares, certificate, certified link, certified cut, authority, cut, inclusion, and archive bodies |
| `history/src/attest/framing.rs` | Domain framing, tag matching, and complete input consumption |

The body postconditions describe the field order, widths, variant tags and
counts. A successful body read accounts for every byte before the remaining
cursor. The API checks that the cursor is empty and decodes each nested domain
with its own codec. The Rust shell validates UTF-8 zones and builds the typed
objects. The differential test exercises the typed API on complete proofs.

The laws check the framing round trip, the signed statement round trip, and
injectivity for signed round messages. The round-trip control rejects an empty
body under a valid tag. The injectivity control erases the signed round size.
