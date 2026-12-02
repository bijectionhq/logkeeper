import Logkeeper.Attest.Cut

namespace Logkeeper.Attest

open Kernel

variable {Digest Payload : Type}

def useSurvivor (current candidate : Nat) : Bool := decide (current < candidate)

private def choose (current candidate : VerifiedArchive Digest) : VerifiedArchive Digest :=
  if useSurvivor current.cut.end_ candidate.cut.end_ then candidate else current

def pickSurvivor : List (VerifiedArchive Digest) → Option (VerifiedArchive Digest)
  | [] => none
  | first :: rest => some (rest.foldl choose first)

private theorem choose_bounds (current candidate : VerifiedArchive Digest) :
    current.cut.end_ ≤ (choose current candidate).cut.end_ ∧
    candidate.cut.end_ ≤ (choose current candidate).cut.end_ := by
  simp only [choose, useSurvivor, decide_eq_true_eq]
  split <;> omega

private theorem greatest (current : VerifiedArchive Digest) (rest : List (VerifiedArchive Digest)) :
    rest.foldl choose current ∈ current :: rest ∧
    ∀ survivor ∈ current :: rest, survivor.cut.end_ ≤ (rest.foldl choose current).cut.end_ := by
  induction rest generalizing current with
  | nil => simp
  | cons next rest ih =>
    have ⟨selected, maximal⟩ := ih (choose current next)
    have ⟨currentBound, nextBound⟩ := choose_bounds current next
    have largest := maximal (choose current next) List.mem_cons_self
    constructor
    · rcases List.mem_cons.mp selected with isChoice | later
      · rw [List.foldl_cons, isChoice]
        unfold choose
        split <;> simp
      · exact List.mem_cons_of_mem _ (List.mem_cons_of_mem _ later)
    · intro survivor present
      rcases List.mem_cons.mp present with first | other
      · exact Nat.le_trans (first ▸ currentBound) largest
      · rcases List.mem_cons.mp other with second | later
        · exact Nat.le_trans (second ▸ nextBound) largest
        · exact maximal survivor (List.mem_cons_of_mem _ later)

def pagePositionsOk (from_ count floor end_ : Nat) : Bool :=
  decide (0 < from_ ∧ floor ≤ from_ ∧ (count = 0 ∨ from_ + count - 1 ≤ end_))

structure VerifiedPage (Payload : Type) where
  private mk ::
  from_ : Nat
  payloads : List Payload

def checkPage [DecidableEq Digest] (leaf : Payload → Digest) (archive : VerifiedArchive Digest)
    (floor from_ : Nat) (payloads : List Payload) : Option (VerifiedPage Payload) :=
  if pagePositionsOk from_ payloads.length floor archive.cut.end_ &&
      (payloads.zipIdx.all fun (value, offset) =>
        archive.leaves[from_ + offset - 1]? == some (leaf value)) then
    some ⟨from_, payloads⟩
  else none

/-- HS2. Bytes in a checked salvage page are the exact committed records at
    those positions, using the payload hash premise in addition to the Merkle premise. -/
theorem page_sound [DecidableEq Digest] {history : History Payload Digest}
    (payloadInj : HInj history.leaf) {archive : VerifiedArchive Digest}
    (archiveLeaves : archive.leaves = history.leaves.take archive.cut.end_)
    {floor from_ : Nat} {payloads : List Payload} {page : VerifiedPage Payload}
    (checked : checkPage history.leaf archive floor from_ payloads = some page) :
    ∀ offset payload, page.payloads[offset]? = some payload →
      (records history.entries)[page.from_ + offset - 1]? = some payload := by
  unfold checkPage at checked
  split at checked
  · rename_i checks
    cases checked
    simp only [Bool.and_eq_true] at checks
    intro offset payload present
    have listed : (payload, offset) ∈ payloads.zipIdx := List.mem_zipIdx_iff_getElem?.mpr (by
      simpa using present)
    have same := beq_iff_eq.mp (List.all_eq_true.mp checks.2 _ listed)
    change archive.leaves[from_ + offset - 1]? = some (history.leaf payload) at same
    have bound := (List.getElem?_eq_some_iff.mp same).1
    rw [archiveLeaves] at bound same
    rw [List.getElem?_take_of_lt (by
      have := List.length_take_le (l := history.leaves) (i := archive.cut.end_)
      omega)] at same
    simp only [History.leaves, List.getElem?_map] at same
    cases actual : (records history.entries)[from_ + offset - 1]? with
    | none => simp [actual] at same
    | some value =>
      simp only [actual, Option.map_some, Option.some.injEq] at same
      exact congrArg some (payloadInj same)
  · contradiction

/-- HS1. Any two verified survivor archives agree at every position that both cover. -/
theorem survivors_agree {history : History Payload Digest}
    {first second : VerifiedArchive Digest}
    (one : first.leaves = history.leaves.take first.cut.end_)
    (two : second.leaves = history.leaves.take second.cut.end_) {i : Nat}
    (firstBound : i < first.cut.end_) (secondBound : i < second.cut.end_) :
    first.leaves[i]? = second.leaves[i]? := by
  rw [one, two, List.getElem?_take_of_lt firstBound, List.getElem?_take_of_lt secondBound]

def retainedPrefix (history : History Payload Digest) (floor end_ : Nat) : List Payload :=
  ((records history.entries).take end_).drop (floor - 1)

/-- HS3. The selected archive has the greatest verified end. The declared
    loss begins immediately after that end, and the retained bytes are the
    selected committed prefix above the floor. -/
theorem declared_loss {history : History Payload Digest} (floor : Nat)
    {survivors : List (VerifiedArchive Digest)} {selected : VerifiedArchive Digest}
    (picked : pickSurvivor survivors = some selected)
    (verified : ∀ archive ∈ survivors,
      archive.cut.end_ ≤ (records history.entries).length ∧
      archive.leaves = history.leaves.take archive.cut.end_) :
    selected ∈ survivors ∧
    (∀ archive ∈ survivors, archive.cut.end_ ≤ selected.cut.end_) ∧
    (records history.entries).length =
      selected.cut.end_ + ((records history.entries).drop selected.cut.end_).length ∧
    (retainedPrefix history floor selected.cut.end_).map history.leaf =
      selected.leaves.drop (floor - 1) := by
  cases survivors with
  | nil => contradiction
  | cons first rest =>
    simp only [pickSurvivor, Option.some.injEq] at picked
    subst selected
    have ⟨member, maximal⟩ := greatest first rest
    have ⟨bound, leaves⟩ := verified _ member
    refine ⟨member, maximal, ?_, ?_⟩
    · rw [List.length_drop]
      omega
    · rw [leaves, retainedPrefix, History.leaves, List.map_drop, List.map_take]

end Logkeeper.Attest
