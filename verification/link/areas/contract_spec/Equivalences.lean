import Logkeeper.Generated.Verus
import Logkeeper.Contract.Spec

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated.contract_spec

open Logkeeper.Contract

private def sealDecision : SealDecision → Spec.Scalar.SealDecision
  | .Install => .install
  | .Same => .same
  | .Fenced => .fenced

private def argDecision (args : ArgDecision) : Spec.Scalar.ArgDecision :=
  ⟨args.empty, args.count, args.record, args.batch⟩

private def putRefusals (refusals : PutRefusals) : Spec.Scalar.PutRefusals :=
  ⟨refusals.fenced, refusals.ended, refusals.trimmed, refusals.conflict, refusals.full⟩

private def trimDecision : TrimDecision → Spec.Scalar.TrimDecision
  | .Fenced => .fenced
  | .Conflict => .conflict
  | .Advance next => .advance next

private def endDecision : EndDecision → Spec.Scalar.EndDecision
  | .Fenced => .fenced
  | .Ended size => .ended size
  | .Conflict => .conflict
  | .Install => .install
  | .Same => .same

private def createDecision : CreateDecision → Spec.Scalar.CreateDecision
  | .Unauthorized => .unauthorized
  | .Ended size => .ended size
  | .Install => .install
  | .Same => .same

theorem link_holds (sealed : Option (Nat × Nat)) (epoch proposal : Nat) :
    holds sealed epoch proposal ↔ Spec.Scalar.holds sealed epoch proposal = true := by
  cases sealed with
  | none => simp [holds, Spec.Scalar.holds]
  | some ballot =>
    rcases ballot with ⟨current, owner⟩
    simp [holds, Spec.Scalar.holds]

theorem link_decide_seal (sealed : Option (Nat × Nat)) (epoch proposal : Nat) :
    sealDecision (decide_seal sealed epoch proposal) =
      Spec.Scalar.decideSeal sealed epoch proposal := by
  cases sealed with
  | none => rfl
  | some ballot =>
    rcases ballot with ⟨current, owner⟩
    by_cases newer : current < epoch
    · have notOlder : ¬epoch < current := Nat.not_lt_of_ge (Nat.le_of_lt newer)
      have different : current ≠ epoch := Nat.ne_of_lt newer
      simp [decide_seal, sealDecision, Spec.Scalar.decideSeal, Spec.Scalar.sealRefuses,
        newer, notOlder, different, Ne.symm different]
    · by_cases same : current = epoch
      · subst current
        by_cases sameHolder : owner = proposal
        · subst owner
          simp [decide_seal, sealDecision, Spec.Scalar.decideSeal, Spec.Scalar.sealRefuses]
        · simp [decide_seal, sealDecision, Spec.Scalar.decideSeal, Spec.Scalar.sealRefuses,
            sameHolder, Ne.symm sameHolder]
      · have older : epoch < current := Nat.lt_of_le_of_ne (Nat.le_of_not_gt newer) (Ne.symm same)
        simp [decide_seal, sealDecision, Spec.Scalar.decideSeal, Spec.Scalar.sealRefuses,
          newer, older, same, Ne.symm same]

theorem link_arg_ok (count : Nat) (anyRecordTooLarge : Bool) (total maxBatchBytes : Nat) :
    argDecision (arg_ok count anyRecordTooLarge total maxBatchBytes) =
      Spec.Scalar.argOk count anyRecordTooLarge total maxBatchBytes := by
  by_cases countLimit : 4096 < count <;>
    simp [arg_ok, argDecision, Spec.Scalar.argOk, maxBatchRecords, countLimit]

theorem link_decide_put (held ended : Bool) (position floor head : Lsn) (identical room : Bool) :
    putRefusals (decide_put held ended position floor head identical room) =
      Spec.Scalar.decidePut held ended position floor head identical room := by
  have extend : ((position : Int) = (head : Int) + 1) ↔ position = head + 1 := by
    rw [← Int.natCast_add_one, Int.natCast_inj]
  have gap : ((position : Int) > (head : Int) + 1) ↔ head + 1 < position := by
    change (head : Int) + 1 < (position : Int) ↔ _
    rw [← Int.natCast_add_one, Int.ofNat_lt]
  have floorCheck : Nat.blt position floor = decide (position < floor) := by
    apply Bool.eq_iff_iff.mpr
    simp
  have overlapCheck : Nat.ble position head = decide (position ≤ head) := by
    apply Bool.eq_iff_iff.mpr
    simp
  cases held <;> cases ended <;> cases identical <;> cases room <;>
    simp [decide_put, putRefusals, Spec.Scalar.decidePut, Spec.Scalar.extendsAt,
      Spec.Scalar.belowFloor, Spec.Scalar.putGap, extend, gap, floorCheck, overlapCheck,
      Bool.or_assoc, Bool.or_comm, Bool.or_left_comm, or_comm]

theorem link_decide_trim (held : Bool) (through floor head : Lsn) :
    trimDecision (decide_trim held through floor head) =
      Spec.Scalar.decideTrim held through floor head := by
  cases held with
  | false => rfl
  | true =>
    by_cases past : head < through
    · simp [decide_trim, trimDecision, Spec.Scalar.decideTrim, Spec.Scalar.trimPastHead, past]
    · by_cases leading : through < floor
      · have floorGe : through + 1 ≤ floor := Nat.succ_le_of_lt leading
        have maxFloor : max floor (through + 1) = floor := Nat.max_eq_left floorGe
        simp [decide_trim, trimDecision, Spec.Scalar.decideTrim, Spec.Scalar.trimPastHead,
          Spec.Scalar.floorAfterTrim, past, leading, maxFloor, Nat.not_le.mpr leading]
      · have throughGe : floor ≤ through := Nat.le_of_not_gt leading
        have maxFloor : max floor (through + 1) = through + 1 :=
          Nat.max_eq_right (Nat.le_trans throughGe (Nat.le_succ _))
        by_cases fits : through < 18446744073709551615
        · have bound : through + 1 < 2 ^ 64 := Nat.succ_lt_succ fits
          have unclipped : clipUnsigned 64 ((through : Int) + 1) = through + 1 :=
            clipUnsigned_nat 64 (through + 1) bound
          simp [decide_trim, trimDecision, Spec.Scalar.decideTrim, Spec.Scalar.trimPastHead,
            Spec.Scalar.floorAfterTrim, past, leading, throughGe, maxFloor, fits, unclipped,
            maxLsn, Nat.not_le.mpr fits]
        · simp [decide_trim, trimDecision, Spec.Scalar.decideTrim, Spec.Scalar.trimPastHead,
            past, leading, throughGe, fits, maxLsn, Nat.le_of_not_gt fits]

theorem link_decide_end (held : Bool) (ended : Option Lsn) (size head : Lsn) :
    endDecision (decide_end held ended size head) = Spec.Scalar.decideEnd held ended size head := by
  cases held with
  | false => rfl
  | true =>
    cases ended with
    | none =>
      by_cases sizeMatches : size = head
      · simp [decide_end, endDecision, Spec.Scalar.decideEnd, Spec.Scalar.equalSize, sizeMatches]
      · simp [decide_end, endDecision, Spec.Scalar.decideEnd, Spec.Scalar.equalSize,
          sizeMatches, Ne.symm sizeMatches]
    | some final =>
      by_cases sizeMatches : size = final
      · simp [decide_end, endDecision, Spec.Scalar.decideEnd, Spec.Scalar.equalSize, sizeMatches]
      · simp [decide_end, endDecision, Spec.Scalar.decideEnd, Spec.Scalar.equalSize,
          sizeMatches, Ne.symm sizeMatches]

theorem link_decide_create (authorized created : Bool) (ended : Option Lsn) :
    createDecision (decide_create authorized created ended) =
      Spec.Scalar.decideCreate authorized created ended := by
  cases authorized <;> cases created <;> cases ended <;> rfl

end Logkeeper.Generated.contract_spec
