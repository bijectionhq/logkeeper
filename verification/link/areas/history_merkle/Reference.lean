import Logkeeper.Attest.Merkle

namespace Logkeeper.Generated.Areas.history_merkle.Reference

abbrev Digest := Vector UInt8 32

def hash (node : Digest → Digest → Digest) : Attest.Merkle.Hash Digest Digest
  | .empty => Vector.replicate 32 0
  | .leaf leaf => leaf
  | .node left right => node left right

def split (size : Nat) : Nat := Attest.Merkle.split size

def inclusionRoot (node : Digest → Digest → Digest) (index size : Nat)
    (leaf : Digest) (path : List Digest) : Option (Digest × List Digest) :=
  Attest.Merkle.inclusion (hash node) index size leaf path

def consistencyRoots (node : Digest → Digest → Digest) (earlier size : Nat)
    (known : Option Digest) (path : List Digest) : Option ((Digest × Digest) × List Digest) :=
  (Attest.Merkle.consistency (hash node) earlier size known path).map
    (fun (first, last, rest) => ((first, last), rest))

end Logkeeper.Generated.Areas.history_merkle.Reference
