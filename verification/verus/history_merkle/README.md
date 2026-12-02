# Authenticated history Merkle proofs

The harness includes the shipped split and proof-recursion code. Inclusion and
consistency work for an arbitrary node hash with one specification function.
The SHA-256 implementation instantiates the node hash at the Rust API boundary.
