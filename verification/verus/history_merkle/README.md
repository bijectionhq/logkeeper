# Authenticated history Merkle proofs

The harness includes the shipped split and proof-recursion code, including the root and path producers. Inclusion and
consistency work for an arbitrary node hash with one specification function.
A generated path consumes every sibling and reconstructs the root. The
SHA-256 implementation instantiates the node hash at the Rust API boundary.
