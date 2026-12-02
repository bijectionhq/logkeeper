import Logkeeper.Generated.Verus
import Logkeeper.Takeover.Decide

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated.stream_repair

open Logkeeper.Takeover in
private def statusModel : MemberStatus → Logkeeper.Takeover.MemberStatus
  | .Healthy => .healthy
  | .Silent elapsed => .silent elapsed
  | .NotFound => .notFound
  | .Retired => .retired
  | .Rekeyed => .rekeyed

open Logkeeper.Takeover in
private def causeModel (slot : Nat) : DueKind → Due
  | .Lost => .lost slot
  | .Rotate => .rotate slot

theorem link_due (status : MemberStatus) (timeout slot : Nat) :
    (spec_due_kind status timeout).map (causeModel slot) =
      Takeover.statusDue timeout slot (statusModel status) := by
  cases status <;> simp [spec_due_kind, statusModel, Takeover.statusDue, causeModel]

open Logkeeper.Takeover

private def reportModel : Action → Decision
  | .Lost => .lost
  | .Degraded => .degraded
  | .Active => .active
  | .Unknown => .unknown
  | .Failed | .Seal _ | .RetrySame | .Move => .failed

private def denied {A : Type} : Except Decision A → Option Decision
  | .error reason => some reason
  | .ok _ => none

private def hasDestination (obs : Observation) (cause : Due) : Bool :=
  (destination obs cause).isSome

theorem link_decide_reports (obs : Observation) (timeout : Nat) (cause : Due)
    (trigger : due obs.status timeout = some cause) :
    (spec_preflight obs.governing.length (obs.usable timeout) (hasDestination obs cause)
      obs.activeCopy obs.quietMembers.length).map reportModel = denied (preflight obs timeout) := by
  have usable : (2 * (obs.usable timeout : Int) ≤ (obs.governing.length : Int)) ↔
      obs.usable timeout < obs.majority := by
    unfold Observation.majority
    omega
  have quiet : (2 * (obs.quietMembers.length : Int) ≤ (obs.governing.length : Int)) ↔
      obs.quietMembers.length < obs.majority := by
    unfold Observation.majority
    omega
  simp only [spec_preflight, preflight, usable, quiet, trigger]
  by_cases enough : obs.usable timeout < obs.majority
  · simp [enough, reportModel, denied]
  · cases destinationFound : destination obs cause
    · simp [enough, destinationFound, hasDestination, reportModel, denied]
    · cases active : obs.activeCopy
      · by_cases unknown : obs.quietMembers.length < obs.majority <;>
          simp [enough, destinationFound, hasDestination, active, unknown, reportModel, denied]
      · simp [enough, destinationFound, hasDestination, active, reportModel, denied]

private def pending (obs : Observation) : Bool := obs.attempt.isSome

theorem link_decide_retries (obs : Observation) (retries : Nat)
    (move : Due × (Kernel.Member × Kernel.Zone)) (previous : obs.last = some .unavailable) :
    Takeover.choose obs retries move =
      @ite Decision (spec_retry_same (pending obs) retries) (Classical.propDecidable _)
        .retrySame .unknown := by
  unfold Takeover.choose spec_retry_same pending
  rw [previous]
  cases obs.attempt <;> by_cases h : 0 < retries <;> simp_all

private def observedMax (obs : Observation) : Nat := obs.observedEpochs.foldl max 0

theorem link_decide_seals (obs : Observation) (retries : Nat)
    (move : Due × (Kernel.Member × Kernel.Zone)) (fresh : obs.last = none)
    (unstarted : obs.attempt = none) (width : observedMax obs ≤ epochMax) :
    choose obs retries move =
      match spec_next_epoch (observedMax obs) with
      | none => .failed
      | some epoch => .seal epoch := by
  have terminal : epochMax = 2^64 - 1 := rfl
  change observedMax obs ≤ 2^64 - 1 at width
  by_cases full : observedMax obs = 2^64 - 1
  · have exhausted : ¬ observedMax obs < epochMax := by omega
    simp [choose, fresh, unstarted, spec_next_epoch, observedMax] at *
    simp_all [epochMax]
  · have below : observedMax obs < epochMax := by omega
    have wrap : observedMax obs + 1 < 2^64 := by omega
    have castAdd : (observedMax obs : Int) + 1 = ((observedMax obs + 1 : Nat) : Int) := by omega
    simp only [choose, fresh, unstarted, Option.isSome_none, Bool.false_eq_true,
      ite_false, spec_next_epoch]
    change (if observedMax obs < epochMax then Decision.seal (observedMax obs + 1) else .failed) = _
    rw [ite_eq_left below, ite_eq_right full, castAdd, clipUnsigned_nat 64 _ wrap]

end Logkeeper.Generated.stream_repair
