import Logkeeper.Attest.Merkle

namespace Logkeeper.Attest

/-- The only signed statement. A head and a canonical link cut use identical
    encodings; the verifier chooses their governing ensembles separately. -/
structure Committed (Digest : Type) where
  stream : Nat
  size : Nat
  root : Digest
  link : Nat
  digest : Digest
  deriving DecidableEq, Repr

/-- A signed round binds the keeper and tree size in addition to the root. -/
structure Round (Digest : Type) where
  keeper : Nat
  size : Nat
  root : Digest
  deriving DecidableEq, Repr

def roundMessage {Digest : Type} (hash : Merkle.Hash (Committed Digest) Digest)
    (keeper : Nat) (statements : List (Committed Digest)) : Round Digest :=
  ⟨keeper, statements.length, Merkle.mth hash statements⟩

end Logkeeper.Attest
