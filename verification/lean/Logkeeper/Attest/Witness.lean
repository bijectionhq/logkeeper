import Logkeeper.Attest.Cut

/-! HX1. Rotation does not revoke signatures under a truncated authority. -/

namespace Logkeeper.Attest

open Kernel

private def witnessHash : Hashing Nat where
  records
    | .empty => 0
    | .leaf value => 2 * value + 1
    | .node left right => 2 * (left + 1) * (right + 1)
  rounds
    | .empty => 0
    | .leaf stmt => stmt.root + stmt.size + 1
    | .node left right => left + right + 1
  genesis _ := 1
  link env := env.index + 1
  truncate := id

private def witnessStream : Stream :=
  ⟨1, ⟨1, 0, 0, 0, ⟨3, 10000, 100, 8, 8⟩, [(⟨1, 11⟩, 1), (⟨2, 22⟩, 2), (⟨3, 33⟩, 3)]⟩⟩

private def stolen (key : Nat) : Bool := key == 11 || key == 22

private def witnessValid (key : Nat) (_ : Round Nat) (_ : Unit) : Bool := stolen key

private def issuedShares : List (Share Nat Unit) := [⟨1, 1, 0, [], ()⟩, ⟨2, 1, 0, [], ()⟩]

private def initialSeal : CertifiedLink Nat Unit :=
  ⟨⟨1, 1, 1, .seal 1 0 7 .writer⟩, ⟨⟨1, 0, 0, 1, 2⟩, issuedShares⟩⟩

private def rotation : CertifiedLink Nat Unit :=
  ⟨⟨1, 2, 2, .reconfigure 1 1 0 ⟨4, 44⟩ 4 0⟩, ⟨⟨1, 1, 9, 2, 3⟩, issuedShares⟩⟩

private def forged (root : Nat) : Certificate Nat Unit :=
  ⟨⟨1, 2, root, 1, 2⟩, issuedShares⟩

private def verifyWitness (links : List (CertifiedLink Nat Unit)) (root : Nat) : Bool :=
  (verifyAnchoredChain witnessHash witnessValid witnessStream (fun _ => true) links).any fun chain =>
    verifyHead witnessHash witnessValid chain (forged root)

-- The oracle grants signature validity only under stolen keys.
example : EUF witnessValid (fun _ _ => False) stolen := by
  intro key _ _ valid honest
  exact Bool.false_ne_true (honest.symm.trans valid)

-- This ensemble violates A-keys(1), so two different roots at size two
-- verify under the old authority. The full authority sees the move at size one.
example :
    ¬ Certificate.AKeys 1 stolen (signersAt witnessStream [initialSeal.link.body] 1) ∧
    verifyWitness [initialSeal] 100 = true ∧ verifyWitness [initialSeal] 101 = true ∧
    verifyWitness [initialSeal, rotation] 100 = false := by
  unfold Certificate.AKeys
  decide +kernel

end Logkeeper.Attest
