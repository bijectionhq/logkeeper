import Logkeeper.Plain.CoveredWal

namespace Logkeeper.Plain.Reader

open Logkeeper.Ideal (BatchSeal)
open Logkeeper.Plain.CoveredWal (completeBatch matchesRoot)

structure Slot (C D : Type) where
  genesisBase : Nat
  accepted : Nat
  trimmed : List C
  live : List C
  seals : List (BatchSeal D)
  tip : Option (BatchSeal D)
  signed : Option (BatchSeal D)

def Slot.commits (s : Slot C D) : List C := s.trimmed ++ s.live

/-- The held portion of `Live::batch_commits`. For an extension, the caller
uses the same positional lookup after overlaying the incoming range. An
empty seal uses a zero-length vector even when it ends before `genesisBase`. -/
def spanCommits (base : Nat) (commits : List C) («seal» : BatchSeal D) : Option (List C) :=
  if «seal».last = «seal».previousLast then some [] else completeBatch base commits «seal»

def batchValid [DecidableEq D] (hash : HashInput C D → D) (base : Nat)
    (commits : List C) («seal» : BatchSeal D) : Bool :=
  match spanCommits base commits «seal» with
  | none => false
  | some batch => matchesRoot hash «seal» batch

/-- The plaintext coverage gate shared by Append, Repair and replay. Other
checks (ciphertext chain, signature and same-end conflicts) precede it. The
`authenticated` flag records the signature and span checks on each seal. -/
def coversThrough [DecidableEq D] (hash : HashInput C D → D) (authenticated : BatchSeal D → Bool)
    (base : Nat) (commits : List C) (through : Nat) : Nat → List (BatchSeal D) → Bool
  | covered, [] => covered == through
  | covered, «seal» :: rest => (authenticated «seal» && batchValid hash base commits «seal») &&
      (decide («seal».previousLast ≤ covered ∧ «seal».last ≤ through) &&
        coversThrough hash authenticated base commits through (max covered «seal».last) rest)

theorem admitting_new_records_requires_signed_batch [DecidableEq D] {hash : HashInput C D → D}
    {authenticated : BatchSeal D → Bool} {base covered through pos : Nat} {commits : List C}
    {seals : List (BatchSeal D)} (checked : coversThrough hash authenticated base commits through covered seals = true)
    (new : covered < pos) (within : pos ≤ through) :
    ∃ «seal» ∈ seals, authenticated «seal» = true ∧ «seal».previousLast < pos ∧ pos ≤ «seal».last ∧
      batchValid hash base commits «seal» = true := by
  induction seals generalizing covered with
  | nil =>
    have same : covered = through := by simpa [coversThrough] using checked
    omega
  | cons «seal» rest ih =>
    have h := checked
    simp only [coversThrough, Bool.and_eq_true, decide_eq_true_eq] at h
    obtain ⟨⟨signed, root⟩, ⟨contiguous, _⟩, tail⟩ := h
    by_cases inSeal : pos ≤ «seal».last
    · exact ⟨«seal», by simp, signed, Nat.lt_of_le_of_lt contiguous new, inSeal, root⟩
    · have newer : max covered «seal».last < pos := by
        exact (Nat.max_lt).mpr ⟨new, Nat.lt_of_not_ge inSeal⟩
      obtain ⟨witness, found, valid⟩ := ih tail newer
      exact ⟨witness, List.mem_cons_of_mem _ found, valid⟩

def heldSealValid [DecidableEq D] (hash : HashInput C D → D) (s : Slot C D) : Option (BatchSeal D) → Bool
  | none => true
  | some «seal» => if «seal».last ≤ s.accepted then batchValid hash s.genesisBase s.commits «seal» else true

/-- `check_state_plain` visits the tip and signed watermark. Visiting an
identical pair twice yields the same answer as the Rust duplicate filter. -/
def stateValid [DecidableEq D] (hash : HashInput C D → D) (s : Slot C D) : Bool :=
  heldSealValid hash s s.tip && heldSealValid hash s s.signed

inductive Refusal where
  | writerFault | invalidData
  deriving DecidableEq

def reopen [DecidableEq D] (hash : HashInput C D → D) (authenticated : BatchSeal D → Bool)
    (s : Slot C D) : Except Refusal (Slot C D) :=
  if coversThrough hash authenticated s.genesisBase s.commits s.accepted (s.genesisBase - 1) s.seals &&
      stateValid hash s then .ok s else .error .invalidData

theorem restore_checks_tip_and_watermark [DecidableEq D] {hash : HashInput C D → D}
    {authenticated : BatchSeal D → Bool} {s restored : Slot C D}
    (opened : reopen hash authenticated s = .ok restored) :
    restored = s ∧ heldSealValid hash restored restored.tip = true ∧
      heldSealValid hash restored restored.signed = true := by
  cases coverage : coversThrough hash authenticated s.genesisBase s.commits s.accepted (s.genesisBase - 1) s.seals
  <;> cases tip : heldSealValid hash s s.tip
  <;> cases signed : heldSealValid hash s s.signed
  <;> simp_all [reopen, stateValid]

theorem restored_tip_is_checked_when_held [DecidableEq D] {hash : HashInput C D → D}
    {authenticated : BatchSeal D → Bool} {s restored : Slot C D} {tip : BatchSeal D}
    (opened : reopen hash authenticated s = .ok restored) (named : restored.tip = some tip)
    (held : tip.last ≤ restored.accepted) : batchValid hash restored.genesisBase restored.commits tip = true := by
  have checked := (restore_checks_tip_and_watermark opened).2.1
  simpa [named, heldSealValid, held] using checked

/-- Keeper pages, `plain_batch`, and the production and reference clients
use the reconstructed commitment vector before serving a complete batch. -/
def serve [DecidableEq D] (hash : HashInput C D → D) (base : Nat) (commits : List C)
    («seal» : BatchSeal D) : Except Refusal (List C) :=
  match spanCommits base commits «seal» with
  | none => .error .writerFault
  | some batch => if matchesRoot hash «seal» batch then .ok batch else .error .writerFault

theorem serving_checks_complete_batch [DecidableEq D] {hash : HashInput C D → D} {base : Nat}
    {commits served : List C} {«seal» : BatchSeal D} (reply : serve hash base commits «seal» = .ok served) :
    spanCommits base commits «seal» = some served ∧ matchesRoot hash «seal» served = true := by
  cases h : spanCommits base commits «seal» with
  | none => simp [serve, h] at reply
  | some batch =>
    cases root : matchesRoot hash «seal» batch <;> simp_all [serve, h]

def trim (s : Slot C D) (n : Nat) : Slot C D :=
  { s with trimmed := s.trimmed ++ s.live.take n, live := s.live.drop n }

theorem trim_preserves_batches (s : Slot C D) (n : Nat) :
    (trim s n).commits = s.commits ∧ (trim s n).seals = s.seals := by
  simp [trim, Slot.commits, List.append_assoc]

/-- The checkpoint format writes the trimmed commitment pages in order,
followed separately by the remaining records and the seals at their ends.
Flattening page chunks with the same concatenation reconstructs those lists. -/
def reconstruct (s : Slot C D) (trimmed live : List (List C))
    (seals : List (List (BatchSeal D))) : Slot C D :=
  { s with trimmed := trimmed.flatten, live := live.flatten, seals := seals.flatten }

theorem reopen_image_preserves_commitment_positions (s : Slot C D) (n : Nat)
    (trimmed live : List (List C)) (seals : List (List (BatchSeal D)))
    (prefixPages : trimmed.flatten = (trim s n).trimmed)
    (livePages : live.flatten = (trim s n).live) (sealPages : seals.flatten = s.seals) :
    (reconstruct s trimmed live seals).commits = s.commits ∧
      (reconstruct s trimmed live seals).seals = s.seals := by
  simpa only [reconstruct, Slot.commits, prefixPages, livePages, sealPages] using
    (show (trim s n).commits = s.commits ∧ s.seals = s.seals from ⟨(trim_preserves_batches s n).1, rfl⟩)

private def sampleHash : HashInput Nat Nat → Nat
  | .empty => 0
  | .leaf _ commitment => commitment
  | .node a b => 10 * a + b

private def sampleSeal : BatchSeal Nat := ⟨1, 0, 0, 7, 42, 0⟩
private def corruptTip : Slot Nat Nat :=
  ⟨1, 1, [], [42], [sampleSeal], some { sampleSeal with plainRoot := 99 }, some sampleSeal⟩

/-- The stored seal map and signed watermark agree. Checking only them
would miss a bad tip root in the separately CRC-checked state frame. -/
theorem restored_tip_control :
    heldSealValid sampleHash corruptTip corruptTip.signed = true ∧
    reopen sampleHash (fun _ => true) corruptTip = .error .invalidData := by
  simp [reopen, coversThrough, stateValid, heldSealValid, corruptTip, sampleSeal, batchValid,
    spanCommits, completeBatch, matchesRoot, merkle, atPositions, Slot.commits, sampleHash]

theorem losing_trimmed_prefix_control :
    spanCommits 1 [2, 3] (⟨3, 0, 0, 0, 123, 3⟩ : BatchSeal Nat) = none := rfl

end Logkeeper.Plain.Reader
