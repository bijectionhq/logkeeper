import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.stream_durable.Reference

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated.stream_durable

open Logkeeper.DurabilityLink Logkeeper.Kernel.Durable

theorem link_gate_release (sequence ending publishedSequence publishedEnd : Nat) :
    cover_published sequence ending publishedSequence publishedEnd ↔
      gateRelease sequence ending publishedSequence publishedEnd = true := by
  simp [cover_published, gateRelease, Gate.coverPublished]

theorem link_gate_halt (halted failed : Bool) :
    gate_halt halted failed ↔ gateHalt halted failed = true := by
  cases halted <;> cases failed <;> simp [gate_halt, gateHalt, Gate.gateHalt]

theorem link_may_discard (through leavesDurable : Nat) :
    leaves_cover through leavesDurable ↔ mayDiscard through leavesDurable = true := by
  simp [leaves_cover, mayDiscard, Plan.mayDiscard]

theorem link_reserve_admits (addsRecord : Bool) (free reserve walBytes : Nat) :
    reserve_admits addsRecord free reserve walBytes ↔
      reserveAdmits addsRecord free reserve walBytes = true := by
  cases addsRecord <;> simp [reserve_admits, reserveAdmits, Plan.reserveAdmits] <;> omega

private def coordinate (cover : Cover) : Nat := cover.sequence * 2 ^ 64 + cover.end

private def fitsWord (cover : Cover) : Prop := cover.end < 2 ^ 64

private def holdsFit (holds : List (Token × Cover)) : Prop :=
  ∀ held ∈ holds, fitsWord held.2

private def inputFits : GateInput → Prop
  | .Planned ending held => fitsWord ending ∧ holdsFit held
  | .Written ending | .Synced ending | .Renamed ending | .Published ending => fitsWord ending
  | .Failed => True

private def replyOf (held : Token × Cover) : Gate.Held Nat :=
  ⟨held.1.«0», coordinate held.2⟩

private def eventOf : GateInput → Gate.Event Nat
  | .Planned ending held => .planned (coordinate ending) (held.map replyOf)
  | .Written ending => .written (coordinate ending)
  | .Synced ending => .synced (coordinate ending)
  | .Renamed ending => .renamed (coordinate ending)
  | .Published ending => .published (coordinate ending)
  | .Failed => .failed

private def effectOf : GateOutput → Gate.Effect Nat
  | .Write ending => .write (coordinate ending)
  | .Sync ending => .sync (coordinate ending)
  | .Rename ending => .rename (coordinate ending)
  | .SyncDirectory ending => .syncDirectory (coordinate ending)
  | .Release held => .release (held.map replyOf)
  | .Stop => .stop

/-- The running gate's compact phase determines the file and directory frontiers. -/
private def liveState (raw : GateState) : Gate.State Nat :=
  let published := coordinate raw.published
  let ending := coordinate raw.target
  let held := raw.held.map replyOf
  match raw.stage with
  | .Ready | .Halted => ⟨published, published, none, published, held, .idle, false⟩
  | .Writing => ⟨published, published, none, published, held, .writing ending, false⟩
  | .Syncing => ⟨ending, published, none, published, held, .syncing ending, false⟩
  | .Renaming => ⟨ending, ending, none, published, held, .renaming ending, false⟩
  | .Publishing => ⟨ending, ending, some ending, published, held, .publishing ending, false⟩

private def targetValid (raw : GateState) : Prop :=
  match raw.stage with
  | .Ready => raw.target = raw.published
  | .Halted => True
  | _ => coordinate raw.published < coordinate raw.target

/-- A halted gate forgets its phase but preserves the visible publication and reply queue.
The model retains its history of the write, file sync and rename. -/
private def Related (raw : GateState) (s : Gate.State Nat) : Prop :=
  (raw.stage = .Halted ∧ s.halted = true ∧
    s.published = coordinate raw.published ∧ s.held = raw.held.map replyOf) ∨
  (raw.stage ≠ .Halted ∧ s = liveState raw ∧ targetValid raw)

private def OutputsMatch (raw : Option GateOutput) (effects : List (Gate.Effect Nat)) : Prop :=
  (raw.toList.map effectOf) = effects

private theorem cover_order (a b : Cover) (ha : fitsWord a) (hb : fitsWord b) :
    cover_le a b ↔ coordinate a ≤ coordinate b := by
  have h := Gate.physical_cover_order a.sequence a.end b.sequence b.end ha hb
  simpa [Gate.coverPublished, Gate.mayRelease, cover_le, coordinate] using
    Iff.of_eq (congrArg (· = true) h)

private theorem cover_equal (a b : Cover) (ha : fitsWord a) (hb : fitsWord b) :
    coordinate a = coordinate b ↔ a = b := by
  constructor
  · intro h
    have ab := (cover_order a b ha hb).mpr (Nat.le_of_eq h)
    have ba := (cover_order b a hb ha).mpr (Nat.le_of_eq h.symm)
    cases a; cases b
    simp only [cover_le, Cover.mk.injEq] at ab ba ⊢
    omega
  · rintro rfl
    rfl

private theorem covered_all (held : List (Token × Cover)) (endCover : Cover)
    (ok : holdsFit held) (bound : fitsWord endCover) :
    all_covered held endCover ↔
      (held.map replyOf).all (fun h => Gate.mayRelease h.cover (coordinate endCover)) = true := by
  induction held with
  | nil => rw [all_covered]; simp
  | cons h t ih =>
    have hbound := ok h (List.mem_cons_self)
    have tbound : holdsFit t := fun v mem => ok v (List.mem_cons_of_mem _ mem)
    rw [all_covered]
    simp only [List.length_cons, Nat.succ_ne_zero, ite_false, List.drop_succ_cons, List.drop_zero,
      List.map_cons, List.all_cons, Bool.and_eq_true]
    have head : cover_le (seqIndex (h :: t) 0).2 endCover ↔
        Gate.mayRelease (replyOf h).cover (coordinate endCover) = true := by
      change cover_le h.2 endCover ↔ decide (coordinate h.2 ≤ coordinate endCover) = true
      exact (cover_order h.2 endCover hbound bound).trans decide_eq_true_iff.symm
    exact and_congr head (ih tbound)

private theorem related_recovered (published : Cover) :
    Related (ready_spec published) (Gate.recovered (coordinate published)) := by
  simp [Related, liveState, targetValid, ready_spec, Gate.recovered]

private def stopped (s : Gate.State Nat) : Gate.State Nat × List (Gate.Effect Nat) :=
  ({ s with held := [], halted := Gate.gateHalt s.halted true }, [.stop])

-- Expose the imported model's step by definitional equality. Its helpers are private to Gate.
private theorem running_step (s : Gate.State Nat) (event : Gate.Event Nat) (live : s.halted = false) :
    Gate.advance s event =
      match event with
      | .planned ending held =>
          if s.phase = .idle ∧ s.written = s.published ∧ s.published ≤ ending ∧
              held.all (fun h => Gate.mayRelease h.cover ending) = true then
            let next := { s with held := held }
            if ending = s.published then Gate.releaseCovered next
            else ({ next with phase := .writing ending }, [.write ending])
          else stopped s
      | .written ending =>
          if s.phase = .writing ending ∧ s.written ≤ ending then
            ({ s with written := ending, phase := .syncing ending }, [.sync ending])
          else stopped s
      | .synced ending =>
          if s.phase = .syncing ending ∧ s.synced ≤ ending ∧ ending = s.written then
            ({ s with synced := ending, phase := .renaming ending }, [.rename ending])
          else stopped s
      | .renamed ending =>
          if s.phase = .renaming ending ∧ s.published ≤ ending ∧ ending = s.synced then
            ({ s with pending := some ending, phase := .publishing ending }, [.syncDirectory ending])
          else stopped s
      | .published ending =>
          if s.phase = .publishing ending ∧ s.pending = some ending then
            Gate.releaseCovered { s with published := ending, pending := none, phase := .idle }
          else stopped s
      | .failed => stopped s := by
  have running : ¬s.halted = true := by simp [live]
  rw [Gate.advance, ite_eq_right running] <;> cases event <;> rfl

private theorem model_release (s : Gate.State Nat) :
    Gate.releaseCovered s =
      if s.held.all (fun h => Gate.mayRelease h.cover s.published) then
        ({ s with held := [] }, if s.held.isEmpty then [] else [.release s.held])
      else stopped s := rfl

private theorem related_release (published : Cover) (held : List (Token × Cover))
    (bound : fitsWord published) (holdBound : holdsFit held) :
    let raw : GateState := ⟨.Ready, published, published, held⟩
    let result := release_spec raw
    let model := Gate.releaseCovered (liveState raw)
    Related result.1 model.1 ∧ OutputsMatch result.2 model.2 := by
  have covers := covered_all held published holdBound bound
  simp only [release_spec, model_release, liveState, GateState.stage, GateState.published,
    GateState.held, GateState.target, Gate.State.held, Gate.State.published]
  by_cases good : all_covered held published
  · have goodModel := covers.mp good
    rw [ite_eq_left good, ite_eq_left goodModel]
    cases held <;> simp [liveState, clear_held, Related, targetValid, OutputsMatch, effectOf]
  · have goodModel := mt covers.mpr good
    rw [ite_eq_right good, ite_eq_right goodModel]
    simp [liveState, stop_spec, with_stage, clear_held, stopped, Gate.gateHalt, Related,
      OutputsMatch, effectOf]

private theorem live_not_halted (raw : GateState) : (liveState raw).halted = false := by
  cases stage : raw.stage <;> simp [liveState, stage]

private theorem related_stop (raw : GateState) :
    let next := stop_spec raw
    let model := stopped (liveState raw)
    Related next.1 model.1 ∧ OutputsMatch next.2 model.2 := by
  cases raw with
  | mk stage target published held =>
    cases stage <;> simp [stop_spec, with_stage, clear_held, liveState, stopped, Gate.gateHalt,
      Related, OutputsMatch, effectOf]

private theorem planned_matches (raw : GateState) (ending : Cover) (held : List (Token × Cover))
    (running : raw.stage ≠ .Halted) (pubWord : fitsWord raw.published)
    (endWord : fitsWord ending) (newHolds : holdsFit held) :
    let next := advance_spec raw (.Planned ending held)
    let model := Gate.advance (liveState raw) (eventOf (.Planned ending held))
    Related next.1 model.1 ∧ OutputsMatch next.2 model.2 := by
  dsimp only
  rw [advance_spec, ite_eq_right running, running_step _ _ (live_not_halted _)]
  simp only [eventOf, planned_spec]
  by_cases idle : raw.stage = .Ready
  · cases raw with
    | mk stage target published old =>
      change stage = .Ready at idle
      subst stage
      simp only [GateState.stage, GateState.published, liveState, Gate.State.phase,
        Gate.State.written, Gate.State.published, eq_self, true_and, not_true_eq_false, false_or]
      have order := cover_order published ending pubWord endWord
      have covered := covered_all held ending newHolds endWord
      by_cases good : cover_le published ending ∧ all_covered held ending
      · have allow : ¬((Stage.Ready ≠ .Ready ∨ ¬cover_le published ending) ∨
            ¬all_covered held ending) := by
          simp [good.1, good.2]
        have le := order.mp good.1
        rw [ite_eq_right allow, ite_eq_left (And.intro le (covered.mp good.2))]
        by_cases same : ending = published
        · subst ending
          simp only [ite_eq_left rfl]
          exact related_release published held pubWord newHolds
        · have distinct : coordinate ending ≠ coordinate published :=
            mt (cover_equal ending published endWord pubWord).mp same
          have forward := Nat.lt_of_le_of_ne le (Ne.symm distinct)
          simp [same, distinct, with_stage, liveState, Related, targetValid, OutputsMatch, effectOf,
            forward]
      · have refuse : ¬cover_le published ending ∨ ¬all_covered held ending := by
          by_cases h : cover_le published ending
          · exact Or.inr fun holds => good ⟨h, holds⟩
          · exact Or.inl h
        have refuseModel : ¬(coordinate published ≤ coordinate ending ∧
            (held.map replyOf).all (fun h => Gate.mayRelease h.cover (coordinate ending)) = true) :=
          fun h => good ⟨order.mpr h.1, covered.mpr h.2⟩
        have reject : (Stage.Ready ≠ .Ready ∨ ¬cover_le published ending) ∨
            ¬all_covered held ending := refuse.elim (fun h => Or.inl (Or.inr h)) Or.inr
        rw [ite_eq_left reject, ite_eq_right refuseModel]
        exact related_stop ⟨.Ready, target, published, old⟩
  · have active : (liveState raw).phase ≠ .idle := by
      cases stage : raw.stage <;> simp_all [liveState]
    have refuse : (raw.stage ≠ .Ready ∨ ¬cover_le raw.published ending) ∨
        ¬all_covered held ending := Or.inl (Or.inl idle)
    rw [ite_eq_left refuse]
    simp only [active, false_and, ↓reduceIte]
    exact related_stop raw

private abbrev modelStep (s : Gate.State Nat) (event : Gate.Event Nat) := Gate.advance s event

/-- One complete transition of the shipped gate, including the updated state, all
storage effects, the ordered reply batch, and the absorbing halt. The offset
bounds are supplied by the Rust `u64` representation. -/
theorem link_gate_advance (raw : GateState) (s : Gate.State Nat) (event : GateInput)
    (related : Related raw s) (pubWord : fitsWord raw.published) (targetWord : fitsWord raw.target)
    (heldWords : holdsFit raw.held) (eventWords : inputFits event) :
    let next := advance_spec raw event
    let model := Gate.advance s (eventOf event)
    Related next.1 model.1 ∧ OutputsMatch next.2 model.2 := by
  dsimp only
  by_cases halted : raw.stage = .Halted
  · have hs : s.halted = true := (by simpa [Related, halted] using related :
      s.halted = true ∧ s.published = coordinate raw.published ∧ s.held = raw.held.map replyOf).1
    rw [advance_spec.eq_def, ite_eq_left halted, Gate.advance, ite_eq_left hs]
    exact ⟨related, rfl⟩
  have live : s = liveState raw ∧ targetValid raw := by simpa [Related, halted] using related
  obtain ⟨rfl, valid⟩ := live
  have stepsAgree : Gate.advance (liveState raw) (eventOf event) =
      modelStep (liveState raw) (eventOf event) := by
    have hs := live_not_halted raw
    generalize liveEq : liveState raw = model at hs ⊢
    obtain ⟨_, _, _, _, _, _, haltedFlag⟩ := model
    change haltedFlag = false at hs
    subst haltedFlag
    rfl
  rw [stepsAgree]
  unfold modelStep
  cases event with
  | Planned ending held =>
    exact planned_matches raw ending held halted pubWord eventWords.1 eventWords.2
  | Failed =>
    simp only [running_step _ _ (live_not_halted _)]
    cases raw with
    | mk stage target published held =>
      cases stage <;> simp_all [advance_spec, stop_spec, with_stage, clear_held, eventOf,
        liveState, stopped, Gate.gateHalt, Related, OutputsMatch, effectOf]
  | Written ending | Synced ending | Renamed ending | Published ending =>
    have frontier : coordinate raw.published ≤ coordinate raw.target := by
      cases stage : raw.stage <;> simp [targetValid, stage] at valid halted
      case Ready => simp [valid]
      all_goals exact Nat.le_of_lt valid
    have same := cover_equal ending raw.target eventWords targetWord
    simp only [running_step _ _ (live_not_halted _)]
    cases raw with
    | mk stage target published held =>
      by_cases ends : ending = target
      · subst ending
        cases stage <;> try solve
          | simp_all [advance_spec, completion_spec, stop_spec, with_stage, clear_held,
              liveState, eventOf, Related, targetValid, stopped, Gate.gateHalt, OutputsMatch, effectOf]
        all_goals
          simp only [advance_spec, completion_spec, liveState, eventOf, GateState.stage,
            GateState.target, GateState.published, GateState.held, reduceCtorEq, ↓reduceIte,
            not_true_eq_false, Gate.State.phase, Gate.State.pending, Gate.State.written,
            Gate.State.synced, Gate.State.published, Gate.State.held, Gate.Phase.publishing.injEq,
            Option.some.injEq, ne_eq, eq_self, false_or, true_and]
          exact related_release target held targetWord heldWords
      · have mismatch : coordinate ending ≠ coordinate target := mt same.mp ends
        have mismatch' := Ne.symm mismatch
        cases stage <;> simp_all [advance_spec, completion_spec, stop_spec, with_stage, clear_held,
          liveState, eventOf, Related, targetValid, stopped, Gate.gateHalt, OutputsMatch, effectOf]

end Logkeeper.Generated.stream_durable
