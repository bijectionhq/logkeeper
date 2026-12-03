import Logkeeper.Generated.Verus
import Logkeeper.Kernel.Seal
import Logkeeper.Generated.Areas.kernel_seal.Projection

namespace Logkeeper.Generated.kernel_seal

open Logkeeper.Kernel

set_option autoImplicit false

/-- On one segment, the election arm needs a winner and the segment's
    Promise majority before it hands a seed to installation. -/
theorem link_seal_phase_next {Payload : Type} [DecidableEq Payload]
    (state : Seal.State Payload) (members : Ensemble)
    (fixed : Seal.required state = [members]) (recovering : state.phase = .recovering) :
    phase_next (Outcome.majority members (fun keeper => Seal.votes state keeper == some .ok))
        (Seal.recover state).isSome = .Install ↔
      ∃ recovery, seededWitness recovery ∈ (Seal.phaseNext state .elect).2 := by
  have quorum : Seal.promiseMajorities state =
      Outcome.majority members (fun keeper => Seal.votes state keeper == some .ok) := by
    simp [Seal.promiseMajorities, fixed, Outcome.quorate]
  rw [← quorum]
  rw [Seal.phaseNext] <;> try exact recovering
  change phase_next (Seal.promiseMajorities state) (Seal.recover state).isSome = .Install ↔
    ∃ r, Seal.Effect.seeded r ∈ ((match Seal.recover state with
      | some r =>
        let holder := Holder.ofSeed state.genesis state.ballot r.seed r.inheritedCut r.floor
          state.guard
        let holder := { holder with nextRpc := state.nextRpc }
        ({ state with phase := .installing holder }, [Seal.Effect.seeded r])
      | none => match Seal.report state with
        | some res => ({ state with phase := .done }, [Seal.Effect.complete res])
        | none => (state, [])) : Seal.Transition Payload).2
  cases election : Seal.recover state with
  | none => cases Seal.report state <;> cases Seal.promiseMajorities state <;> simp [phase_next]
  | some recovery =>
    have majority : Seal.promiseMajorities state = true := by
      cases h : Seal.promiseMajorities state <;> simp_all [Seal.recover]
    simp [phase_next, majority]

/-- Entering installation closes the definitive-reply path. -/
theorem link_seal_report {Payload : Type} (state : Seal.State Payload)
    (holder : Holder.State Payload) (installing : state.phase = .installing holder) :
    may_report_refusal true ↔ reportWitness (Seal.report state) = true := by
  simp [may_report_refusal, reportWitness, Seal.report, installing]

end Logkeeper.Generated.kernel_seal
