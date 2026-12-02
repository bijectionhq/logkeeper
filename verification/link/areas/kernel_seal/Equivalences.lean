import Logkeeper.Generated.Verus
import Logkeeper.Kernel.Seal

namespace Logkeeper.Generated.kernel_seal

open Logkeeper.Kernel

set_option autoImplicit false

private def seededWitness {Payload : Type} (recovery : Seal.Recovery Payload) : Seal.Effect Payload :=
  .seeded recovery

/-- The election arm hands a seed to installation exactly when recovery has
    a winner and the required promise majorities. -/
theorem link_seal_phase_next {Payload : Type} [DecidableEq Payload]
    (state : Seal.State Payload) (recovering : state.phase = .recovering) :
    phase_next (Seal.promiseMajorities state) (Seal.recover state).isSome = .Install ↔
      ∃ recovery, seededWitness recovery ∈ (Seal.phaseNext state .elect).2 := by
  rw [Seal.phaseNext] <;> try exact recovering
  change phase_next (Seal.promiseMajorities state) (Seal.recover state).isSome = .Install ↔
    ∃ r, Seal.Effect.seeded r ∈ ((match Seal.recover state with
      | some r =>
        let holder := Holder.ofSeed state.genesis state.ballot r.seed r.inheritedCut r.floor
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

private def reportWitness {Payload : Type} (reply : Option (Seal.Result Payload)) : Bool :=
  reply.isSome

/-- Entering installation closes the definitive-reply path. -/
theorem link_seal_report {Payload : Type} (state : Seal.State Payload)
    (holder : Holder.State Payload) (installing : state.phase = .installing holder) :
    may_report_refusal true ↔ reportWitness (Seal.report state) = true := by
  simp [may_report_refusal, reportWitness, Seal.report, installing]

end Logkeeper.Generated.kernel_seal
