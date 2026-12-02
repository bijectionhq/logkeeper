import Logkeeper.Kernel.Interface
import Logkeeper.Attest.Statement

/-! The kernel-facing inputs to authenticated history. -/

namespace Logkeeper.Attest

open Kernel

structure LinkEnvelope (Digest : Type) where
  stream : Nat
  index : Nat
  previous : Digest
  body : Link
  deriving DecidableEq, Repr

/-- Domain-specific hashing functions. Injectivity is a premise of the
    corresponding soundness theorem, separate from the executable verifier. -/
structure Hashing (Digest : Type) where
  records : Merkle.Hash Digest Digest
  rounds : Merkle.Hash (Committed Digest) Digest
  genesis : Genesis → Digest
  link : LinkEnvelope Digest → Digest
  truncate : Digest → Nat

structure Stream where
  id : Nat
  genesis : Genesis
  deriving DecidableEq, Repr

structure History (Payload Digest : Type) where
  stream : Stream
  entries : List (Entry Payload)
  leaf : Payload → Digest

variable {Payload Digest : Type}

def History.leaves (history : History Payload Digest) : List Digest :=
  (records history.entries).map history.leaf

def History.chain (history : History Payload Digest) : List Link := links history.entries

/-- I2 at the keeper output boundary. Retention supplies the whole durable
    leaf front even when the corresponding payloads have been trimmed. -/
structure CommittedViews (history : History Payload Digest) where
  committed : Nat → Nat → List (Entry Payload)
  ledger : Nat → Nat → List Digest
  keeperPrefix : ∀ keeper time, committed keeper time <+: history.entries
  ledgerExact : ∀ keeper time, ledger keeper time = (records (committed keeper time)).map history.leaf

def History.atTime (model : Kernel.Interface Payload Digest) (streamId time : Nat) :
    History Payload Digest :=
  ⟨⟨streamId, model.genesis⟩, model.history time, model.leaf⟩

private def retainedLeaves (model : Kernel.Interface Payload Digest) (keeper time : Nat) :
    List Digest :=
  let size := (records (model.keeperCut keeper time)).length
  (List.ofFn fun i : Fin size => model.leafAt keeper time (i.val + 1)).filterMap id

private theorem retainedLeaves_eq (model : Kernel.Interface Payload Digest) (keeper time : Nat) :
    retainedLeaves model keeper time = (records (model.keeperCut keeper time)).map model.leaf := by
  let payloads := records (model.keeperCut keeper time)
  have leafAt (i : Fin payloads.length) :
      model.leafAt keeper time (i.val + 1) = some (model.leaf payloads[i.val]) :=
    model.leavesDurable keeper time (i.val + 1) _ (Nat.zero_lt_succ _) (by
      change payloads[i.val + 1 - 1]? = some _
      simpa only [Nat.add_sub_cancel] using List.getElem?_eq_getElem i.isLt)
  change (List.ofFn fun i : Fin payloads.length =>
    model.leafAt keeper time (i.val + 1)).filterMap id = payloads.map model.leaf
  have indexed :
      (List.ofFn fun i : Fin payloads.length => model.leafAt keeper time (i.val + 1)) =
        List.ofFn (fun i : Fin payloads.length => some (model.leaf payloads[i.val])) :=
    congrArg List.ofFn (funext leafAt)
  rw [indexed]
  change (List.ofFn (some ∘ (model.leaf ∘ (fun i : Fin payloads.length => payloads[i.val])))).filterMap id = _
  rw [← List.map_ofFn, ← List.map_ofFn, List.ofFn_getElem]
  simp [List.filterMap_map]

/-- Interpret the published I2 interface at a fixed point in the execution.
    Round release events refer only to views at or before that point. -/
def CommittedViews.ofKernel (model : Kernel.Interface Payload Digest) (streamId now : Nat) :
    CommittedViews (History.atTime model streamId now) where
  committed keeper time := if time ≤ now then model.keeperCut keeper time else []
  ledger keeper time := if time ≤ now then retainedLeaves model keeper time else []
  keeperPrefix keeper time := by
    split
    · rename_i earlier
      exact (model.keeperCutPrefix keeper time).trans (model.grows earlier)
    · exact List.nil_prefix
  ledgerExact keeper time := by
    dsimp only [History.atTime]
    by_cases earlier : time ≤ now
    · simp [earlier, retainedLeaves_eq]
    · simp [earlier, records]

theorem records_prefix {a b : List (Entry Payload)} (front : a <+: b) :
    records a <+: records b := by
  obtain ⟨suffix, rfl⟩ := front
  exact ⟨records suffix, by simp [records]⟩

theorem links_prefix {a b : List (Entry Payload)} (front : a <+: b) :
    links a <+: links b := by
  obtain ⟨suffix, rfl⟩ := front
  exact ⟨links suffix, by simp [links]⟩

end Logkeeper.Attest
