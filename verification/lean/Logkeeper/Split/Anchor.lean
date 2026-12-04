import Logkeeper.Split

namespace Logkeeper.Split.Anchor

/-- A rootless split carries a `Sealed` checkpoint whose certificate verifies
the header's segment ID and this exact cut. The full genesis comes from a
keeper `Describe` or the first entry of the inclusion proof's walk. -/
structure SealedHeader (D : Type) where
  segment : Nat
  cut : Cut D

def start (header : SealedHeader D) (verifiedBasis : Bool) (genesisId : Nat) : Option (Cut D) :=
  if verifiedBasis && (genesisId == header.segment) then some header.cut else none

theorem rootless_split_start_binds_genesis {header : SealedHeader D} {verifiedBasis : Bool}
    {genesisId : Nat} {cut : Cut D} (started : start header verifiedBasis genesisId = some cut) :
    verifiedBasis = true ∧ genesisId = header.segment ∧ cut = header.cut := by
  cases verifiedBasis with
  | false => simp [start] at started
  | true =>
    by_cases matched : genesisId = header.segment
    · have h : header.cut = cut := by simpa [start, matched] using started
      exact ⟨rfl, matched, h.symm⟩
    · simp [start, matched] at started

structure Link (D : Type) where
  previousId : Nat
  previousBase : Nat
  endCut : Cut D

structure Genesis (D : Type) where
  identity : Nat × Nat
  base : Nat
  predecessor : Option (Link D)

def checksHop (segmentId : Genesis D → Nat) (verifyFence : Genesis D → Cut D → Bool)
    (db : Nat × Nat) (current previous : Genesis D) : Bool :=
  match current.predecessor with
  | none => false
  | some link => previous.identity == db && segmentId previous == link.previousId &&
      previous.base == link.previousBase && verifyFence previous link.endCut

def checksWalk (segmentId : Genesis D → Nat) (verifyFence : Genesis D → Cut D → Bool)
    (db : Nat × Nat) : Genesis D → List (Genesis D) → Bool
  | _, [] => true
  | current, previous :: rest => checksHop segmentId verifyFence db current previous &&
      checksWalk segmentId verifyFence db previous rest

def VerifiedWalk (segmentId : Genesis D → Nat) (verifyFence : Genesis D → Cut D → Bool)
    (db : Nat × Nat) : Genesis D → List (Genesis D) → Prop
  | _, [] => True
  | current, previous :: rest =>
      (∃ link, current.predecessor = some link ∧ previous.identity = db ∧
        segmentId previous = link.previousId ∧ previous.base = link.previousBase ∧
        verifyFence previous link.endCut = true) ∧
      VerifiedWalk segmentId verifyFence db previous rest

theorem proof_walk_checks_every_predecessor (segmentId : Genesis D → Nat)
    (verifyFence : Genesis D → Cut D → Bool) (db : Nat × Nat) (current : Genesis D)
    (walk : List (Genesis D)) (valid : checksWalk segmentId verifyFence db current walk = true) :
    VerifiedWalk segmentId verifyFence db current walk := by
  induction walk generalizing current with
  | nil => trivial
  | cons previous rest ih =>
    have parts := (Bool.and_eq_true_iff.mp valid)
    have hop := parts.1
    cases h : current.predecessor with
    | none => simp [checksHop, h] at hop
    | some link =>
      simp only [checksHop, h, Bool.and_eq_true, beq_iff_eq] at hop
      obtain ⟨⟨⟨identity, idMatch⟩, base⟩, fence⟩ := hop
      exact ⟨⟨link, h, identity, idMatch, base, fence⟩, ih previous parts.2⟩

/-- The feed fetches predecessor geneses by ID. With authenticated initial
genesis and the collision premise, `Describe` cannot replace any link that
the installing CAS checked, including the predecessor's fence. -/
theorem feed_fetch_preserves_checked_link (segmentId : Genesis D → Nat)
    (bindsGenesis : ∀ a b, segmentId a = segmentId b → a = b)
    (verifyFence : Genesis D → Cut D → Bool) (db : Nat × Nat)
    (current installed returned : Genesis D) (fetch : segmentId returned = segmentId installed)
    (admitted : checksHop segmentId verifyFence db current installed = true) :
    checksHop segmentId verifyFence db current returned = true := by
  rw [bindsGenesis returned installed fetch]
  exact admitted

/-- `find_recorded_end` takes the verified sealed checkpoint's cut for its
segment. `Log::read` truncates even a keeper page with an extra record. -/
def capPage (endAt : Nat) (positions : List Nat) : List Nat :=
  positions.takeWhile (fun p => decide (p ≤ endAt))

theorem split_read_never_yields_above_end (cut : Cut D) (positions : List Nat) :
    ∀ pos ∈ capPage cut.through positions, pos ≤ cut.through := by
  have capped := List.all_takeWhile (l := positions) (p := fun p => decide (p ≤ cut.through))
  intro pos included
  exact of_decide_eq_true (List.all_eq_true.mp capped pos included)

/-- `check_anchor` treats the resolved end as authoritative for a segment proof. -/
def positionWithin (committed position : Nat) : Bool := decide (position ≤ committed)

theorem split_proof_never_accepts_above_end (cut : Cut D) (pos : Nat)
    (accepted : positionWithin cut.through pos = true) : pos ≤ cut.through :=
  of_decide_eq_true accepted

/-- A parked split leaves the exact root, basis and digest available to the
root-proof branch. A successful root check at the carried cut authenticates
the same prefix after the split. -/
theorem parked_split_root_proof {D R Fence Parked S : Type} {H : D → R → D}
    (hinj : Logkeeper.Ideal.ChainInjective H) (zero : D) (cut : Cut D) (root candidate : Nat → R)
    (basis : Parked) (succ : S)
    (verified : Logkeeper.Ideal.chainTo H zero root cut.through = cut.chain)
    (reachesCut : Logkeeper.Ideal.chainTo H zero candidate cut.through = cut.chain) :
    let record : Record D (Nat → R) Fence Parked S := settle (.cold cut root basis) succ
    record.root = some root ∧ record.basis = .parked basis ∧
      Logkeeper.Ideal.Agree candidate root record.cut.through :=
  ⟨rfl, rfl, Logkeeper.Ideal.agree_of_chainTo hinj zero (reachesCut.trans verified.symm)⟩

theorem wrong_first_genesis_control :
    start (⟨5, ⟨9, 0⟩⟩ : SealedHeader Nat) true 4 = none := rfl

theorem missing_end_cap_control :
    capPage 9 [9, 10] = [9] ∧ positionWithin 9 10 = false := ⟨rfl, rfl⟩

end Logkeeper.Split.Anchor
