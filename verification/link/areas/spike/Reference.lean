import Std

namespace Logkeeper.LinkSpike

abbrev Digest := Vector UInt8 32

inductive Request where
  | keep (minimumEpoch : Nat) (digests : List Digest)
  | reset

def step (request : Request) (epoch : Nat) : List Digest :=
  match request with
  | .keep minimumEpoch digests => if minimumEpoch ≤ epoch then digests else []
  | .reset => []

def score (mark : Nat → Nat) (entries : List (Nat × Digest))
    (overrides : Nat → Option Nat) : List (Nat × Digest) :=
  entries.map fun (tag, digest) => ((overrides tag).getD (mark tag), digest)

end Logkeeper.LinkSpike
