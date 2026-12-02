# Authenticated history rules

The harness includes the shipped verifier factors. It proves distinct eligible
quorum size, canonical chain continuity and roster binding, head and end bounds,
genesis identity, roster identity lifecycle, archive page bounds and selection
of the greatest verified survivor cut.

The shared kernel authority checks epoch transitions, placement, and cut
indices. The Rust tests exercise those rules through the history verifier.
Cryptographic validity is supplied by the SHA-256 and Ed25519 verifier.
