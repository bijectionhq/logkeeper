import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.spike.Reference

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.Generated.spike

private def project : Request → LinkSpike.Request
  | .Keep batch => .keep batch.floor batch.records
  | .Reset => .reset

theorem link_step (request : Request) (epoch : Nat) :
    step request epoch = LinkSpike.step (project request) epoch := by
  cases request <;> rfl

theorem link_scored_requests (mark : Nat → Nat) (entries : List (Nat × LinkSpike.Digest))
    (overrides : Nat → Option Nat) :
    scored_requests mark entries overrides = LinkSpike.score mark entries overrides := by
  apply List.ext_getElem
  · simp [scored_requests, seqNew, LinkSpike.score]
  · intro i _ hright
    have bound : i < entries.length := by simpa [LinkSpike.score] using hright
    cases lookup : overrides entries[i].1 <;>
      simp [scored_requests, mark_tag, seqNew, LinkSpike.score, seqIndex, mapContains, mapIndex, lookup]

end Logkeeper.Generated.spike
