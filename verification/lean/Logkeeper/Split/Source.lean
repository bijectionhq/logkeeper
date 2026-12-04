import Logkeeper.Ideal.Theorems
import Logkeeper.Keeper.Retention

namespace Logkeeper.Split.Source

open Logkeeper.Ideal

variable {HeadView Error : Type}

inductive Operation where
  | append | fence | seal | reseal
  deriving DecidableEq

inductive Authority (Head Error : Type) where
  | openHead
  | split (current : Head)
  | readFailed (error : Error)

inductive Decision (Head Error : Type) where
  | sendAllowed
  | ended (current : Head) (returnsWriter : Bool)
  | refused (error : Error) (returnsWriter : Bool)

/-- `check_split_open`, and the corresponding first head check of seal and
reseal. A settled split is checked before comparing the requested version.
Only reseal has an input writer to return on an authority read error. -/
def preflight (op : Operation) (_expected : Nat) : Authority HeadView Error → Decision HeadView Error
  | .openHead => .sendAllowed
  | .split current => .ended current false
  | .readFailed error => .refused error (decide (op = .reseal))

def canSend : Decision HeadView Error → Bool
  | .sendAllowed => true
  | _ => false

theorem observed_split_refuses_without_send (op : Operation) (expected : Nat) (current : HeadView) :
    let decision : Decision HeadView Error := preflight op expected (.split current)
    decision = .ended current false ∧ canSend decision = false := ⟨rfl, rfl⟩

theorem failed_authority_read_refuses_without_send (op : Operation) (expected : Nat) (error : Error) :
    let decision : Decision HeadView Error := preflight op expected (.readFailed error)
    canSend decision = false := rfl

/-- After the split CAS a strongly consistent head read either sees the
settled record or fails. Calls that started before the CAS use the fence
bound for any quorum-held append. This covers historical admissions too. -/
theorem overlapping_append_cannot_commit_above_split {K W R D X : Type} [DecidableEq K]
    {H : D → R → D} (hinj : ChainInjective H) {d0 : D} {s : Sys K W R X}
    (reachable : Reachable H d0 s) {segment pos : Nat} {fence : SealRec K}
    (recordedFence : s.sealed segment = some fence) (commit : Committed s segment pos) :
    pos ≤ fence.E := t1c_committed_le_end hinj reachable recordedFence commit

theorem possible_overlap_hold_remains_unknown (peerFence missing recordedFence expired : Bool) :
    Logkeeper.Keeper.Retention.postSend true peerFence missing recordedFence expired = .unknown :=
  Logkeeper.Keeper.Retention.possible_hold_stays_unknown peerFence missing recordedFence expired

theorem unchecked_append_control :
    canSend (preflight .append 0 (.split 7 : Authority Nat Nat)) = false ∧
    canSend (.sendAllowed : Decision Nat Nat) = true := ⟨rfl, rfl⟩

theorem returning_writer_on_ended_control :
    preflight .reseal 0 (.split 7 : Authority Nat Nat) ≠ .ended 7 true := by
  intro wrong
  change Decision.ended (Error := Nat) 7 false = .ended 7 true at wrong
  cases wrong

end Logkeeper.Split.Source
