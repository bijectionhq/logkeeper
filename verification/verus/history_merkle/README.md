# Authenticated history Merkle proofs

The harness includes the shipped split and proof-recursion code, including
the root and path producers. Inclusion and consistency work for an arbitrary
node hash. The split control tests the strict upper bound on the selected
power of two. The path producer control adds a sibling to a singleton tree
and fails the postcondition that replay consumes every sibling and returns
the root. The SHA-256 implementation instantiates the node hash at the Rust
API boundary.
