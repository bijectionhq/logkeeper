import Logkeeper.Kernel.Durable.Disk

namespace Logkeeper.Kernel.Durable.Engine

set_option warningAsError true

open Disk

variable {Stream Image Request Reply : Type} [DecidableEq Stream]

structure Receipt (Stream Request Reply : Type) where
  stream : Stream
  request : Request
  readAt : Nat
  value : Reply
  deriving Repr, DecidableEq

abbrev Held (Stream Request Reply : Type) := Gate.Held (Receipt Stream Request Reply)
abbrev Effect (Stream Request Reply : Type) := Gate.Effect (Receipt Stream Request Reply)

/-- `readAt` names the decision's input image. Its release cover includes the
    decision and can also cover other operations in the round. -/
def Justified (m : Interpreter Image Request Reply) (d : Journal Stream Image Request)
    (held : Held Stream Request Reply) : Prop :=
  held.reply.readAt < held.cover ∧ held.cover ≤ d.log.length ∧
  d.log[held.reply.readAt]? = some (held.reply.stream, .request held.reply.request) ∧
  held.reply.value = (m.decide (image m d held.reply.readAt held.reply.stream)
    held.reply.request).2

def receiptAt (m : Interpreter Image Request Reply) (d : Journal Stream Image Request)
    (cover index : Nat) : Option (Held Stream Request Reply) :=
  match d.log[index]? with
  | some (s, .request r) => some ⟨⟨s, r, index, (m.decide (image m d index s) r).2⟩, cover⟩
  | _ => none

/-- Request decisions have positions in the logical journal, including those
    with no physical effect. A physical cover can name a whole group of them. -/
def plan (m : Interpreter Image Request Reply) (before : Journal Stream Image Request)
    (rows : List (Row Stream Request)) : List (Held Stream Request Reply) :=
  let after := before.append rows
  (List.range' before.log.length rows.length).filterMap (receiptAt m after after.log.length)

private theorem planned_facts (m : Interpreter Image Request Reply)
    (before : Journal Stream Image Request) (rows : List (Row Stream Request))
    {held : Held Stream Request Reply} (member : held ∈ plan m before rows) :
    Justified m (before.append rows) held ∧ before.log.length ≤ held.reply.readAt := by
  obtain ⟨index, inRound, decoded⟩ := List.mem_filterMap.mp member
  simp only [receiptAt] at decoded
  split at decoded
  · rename_i s r row
    cases decoded
    obtain ⟨first, last⟩ := List.mem_range'_1.mp inRound
    exact ⟨⟨by simpa [Journal.append] using last, Nat.le_refl _, row, rfl⟩, first⟩
  · simp at decoded

private theorem append_justified (m : Interpreter Image Request Reply)
    (d : Journal Stream Image Request) (rows : List (Row Stream Request))
    {held : Held Stream Request Reply} (good : Justified m d held) :
    Justified m (d.append rows) held := by
  obtain ⟨readsBefore, covered, row, value⟩ := good
  have atValid := Nat.lt_of_lt_of_le readsBefore covered
  refine ⟨readsBefore, by simpa [Journal.append] using Nat.le_trans covered (Nat.le_add_right _ _), ?_, ?_⟩
  · simpa only [Journal.append, List.getElem?_append_left atValid] using row
  · rw [image_append_of_le m d rows (Nat.le_of_lt atValid)]
    exact value

structure State (Stream Image Request Reply : Type) where
  disk : Journal Stream Image Request
  gate : Gate.State (Receipt Stream Request Reply)

def State.initial (base : Stream → Image) : State Stream Image Request Reply :=
  ⟨⟨base, []⟩, Gate.recovered 0⟩

def State.extend (s : State Stream Image Request Reply) (m : Interpreter Image Request Reply)
    (rows : List (Row Stream Request)) : State Stream Image Request Reply × List (Effect Stream Request Reply) :=
  let disk := s.disk.append rows
  let (gate, effects) := Gate.advance s.gate (.planned disk.log.length (plan m s.disk rows))
  (⟨disk, gate⟩, effects)

inductive Completion where
  | written (ending : Nat)
  | synced (ending : Nat)
  | renamed (ending : Nat)
  | published (ending : Nat)
  | failed
  deriving Repr, DecidableEq

def Completion.event : Completion → Gate.Event T
  | .written n => .written n
  | .synced n => .synced n
  | .renamed n => .renamed n
  | .published n => .published n
  | .failed => .failed

def State.complete (s : State Stream Image Request Reply) (completion : Completion) :
    State Stream Image Request Reply × List (Effect Stream Request Reply) :=
  let (gate, effects) := Gate.advance s.gate completion.event
  ({s with gate}, effects)

/-- The selected marker is read before replay, and every stream whose checked
    header identifies damaged data is recorded as `Lose` before service opens. -/
def State.boot (s : State Stream Image Request Reply) (ending : Nat) (lost : List Stream) :
    State Stream Image Request Reply :=
  let disk := (s.disk.recover ending).append (lost.map fun stream => (stream, .lose))
  ⟨disk, Gate.recovered disk.log.length⟩

/-- DU5 and DU11 at the service boundary. A checked body failure overrides
    the old image only for the stream it names. Every other stream is replayed
    from the selected prefix in full. -/
theorem boot_image (m : Interpreter Image Request Reply) (s : State Stream Image Request Reply)
    (ending : Nat) (lost : List Stream) (stream : Stream) :
    image m (s.boot ending lost).disk (s.boot ending lost).gate.published stream =
      if stream ∈ lost then m.gone else image m s.disk ending stream := by
  change replay m stream (s.disk.base stream)
    ((s.disk.log.take ending ++ _).take (s.disk.log.take ending ++ _).length) = _
  rw [List.take_length, replay_append, replay_losses]
  rfl

inductive Event (Stream Request : Type) where
  | plan (rows : List (Row Stream Request))
  | complete (completion : Completion)
  | restart (ending : Nat) (lost : List Stream)
  | checkpoint (boundary : Nat)

/-- A checkpoint switches its physical representation at a published boundary.
    `checkpoint_transparent` proves the abstraction is unchanged. `restart`
    denotes a successful boot, after any confirmed recovery-time loss round. -/
inductive Next (m : Interpreter Image Request Reply) : State Stream Image Request Reply →
    Event Stream Request → State Stream Image Request Reply → List (Effect Stream Request Reply) → Prop
  | plan {s rows} : s.gate.halted = false → s.gate.phase = .idle →
      s.gate.written = s.disk.log.length → s.gate.written = s.gate.published →
      Next m s (.plan rows) (s.extend m rows).1 (s.extend m rows).2
  | complete {s completion} :
      (completion.event : Gate.Event (Receipt Stream Request Reply)).completedWrite ≤ s.disk.log.length →
      Next m s (.complete completion) (s.complete completion).1 (s.complete completion).2
  | restart {s ending lost} : CrashEnd s.gate ending →
      Next m s (.restart ending lost) (s.boot ending lost) []
  | checkpoint {s boundary} : s.gate.halted = false → boundary ≤ s.gate.published →
      Next m s (.checkpoint boundary) s []

inductive Reachable (m : Interpreter Image Request Reply) : State Stream Image Request Reply → Prop
  | initial (base) : Reachable m (.initial base)
  | step {s e t effects} : Reachable m s → Next m s e t effects → Reachable m t

inductive Later (m : Interpreter Image Request Reply) :
    State Stream Image Request Reply → State Stream Image Request Reply → Prop
  | refl (s) : Later m s s
  | step {s t u e effects} : Later m s t → Next m t e u effects → Later m s u

private theorem completion_newlyHeld (completion : Completion) :
    (completion.event : Gate.Event T).newlyHeld = [] := by cases completion <;> rfl

private theorem gate_reachable (m : Interpreter Image Request Reply) {s : State Stream Image Request Reply}
    (reachable : Reachable m s) : Gate.Reachable s.gate := by
  induction reachable with
  | initial => exact .recovered _
  | step _ transition ih =>
    cases transition with
    | plan => exact .step ih _
    | complete => exact .step ih _
    | restart => exact .recovered _
    | checkpoint => exact ih

theorem positions_ordered (m : Interpreter Image Request Reply) {s : State Stream Image Request Reply}
    (reachable : Reachable m s) : Gate.Ordered s.gate ∧ s.gate.written ≤ s.disk.log.length := by
  refine ⟨Gate.positions_ordered (gate_reachable m reachable), ?_⟩
  induction reachable with
  | initial => exact Nat.le_refl _
  | step _ transition ih =>
    cases transition with
    | plan =>
      simp only [State.extend, Journal.append, List.length_append]
      exact Gate.written_bound _ _ (Nat.le_trans ih (Nat.le_add_right _ _)) (Nat.zero_le _)
    | complete fits => exact Gate.written_bound _ _ ih fits
    | restart => exact Nat.le_refl _
    | checkpoint => exact ih

private theorem holds_justified (m : Interpreter Image Request Reply)
    {s : State Stream Image Request Reply} (reachable : Reachable m s) :
    ∀ held ∈ s.gate.held, Justified m s.disk held := by
  induction reachable with
  | initial => simp [State.initial, Gate.recovered]
  | step _ transition ih =>
    intro held member
    cases transition with
    | plan =>
      rcases List.mem_append.mp (Gate.held_origin _ _ member) with old | new
      · exact append_justified m _ _ (ih _ old)
      · exact (planned_facts m _ _ new).1
    | complete =>
      apply ih
      simpa only [completion_newlyHeld, List.append_nil] using Gate.held_origin _ _ member
    | restart => simp [State.boot, Gate.recovered] at member
    | checkpoint => exact ih _ member

private theorem pending_reads_after_frontier (m : Interpreter Image Request Reply)
    {s : State Stream Image Request Reply} (reachable : Reachable m s) :
    ∀ held ∈ s.gate.held, s.gate.published ≤ held.reply.readAt := by
  induction reachable with
  | initial => simp [State.initial, Gate.recovered]
  | step _ transition ih =>
    intro held member
    cases transition with
    | plan _ _ written stable =>
      simp only [State.extend]
      rw [(Gate.planned_keeps_positions _ _ _).1]
      rcases List.mem_append.mp (Gate.held_origin _ _ member) with old | new
      · exact ih held old
      · rw [← stable, written]
        exact (planned_facts m _ _ new).2
    | complete =>
      simp only [State.complete]
      rw [Gate.held_keeps_published _ _ member]
      apply ih
      simpa only [completion_newlyHeld, List.append_nil] using Gate.held_origin _ _ member
    | restart => simp [State.boot, Gate.recovered] at member
    | checkpoint => exact ih _ member

theorem released_reads_after_frontier (m : Interpreter Image Request Reply)
    {s t : State Stream Image Request Reply} {e : Event Stream Request} {effects : List (Effect Stream Request Reply)}
    (reachable : Reachable m s) (transition : Next m s e t effects)
    {replies : List (Held Stream Request Reply)} (released : Gate.Effect.release replies ∈ effects)
    {held : Held Stream Request Reply} (member : held ∈ replies) :
    s.gate.published ≤ held.reply.readAt := by
  have pending := pending_reads_after_frontier m reachable
  cases transition with
  | plan _ _ written stable =>
    rcases List.mem_append.mp (Gate.released_origin _ _ released member) with old | new
    · exact pending _ old
    · rw [← stable, written]
      exact (planned_facts m _ _ new).2
  | complete =>
    apply pending
    simpa only [completion_newlyHeld, List.append_nil] using Gate.released_origin _ _ released member
  | restart => simp at released
  | checkpoint => simp at released

/-- DU4. Each released reply is the deterministic decision on the exact input
    prefix of its request, and every entry read by that decision lies below its
    published cover. -/
theorem cover_is_dependency (m : Interpreter Image Request Reply)
    {s t : State Stream Image Request Reply} {e : Event Stream Request} {effects : List (Effect Stream Request Reply)}
    (reachable : Reachable m s) (transition : Next m s e t effects)
    {replies : List (Held Stream Request Reply)} (released : Gate.Effect.release replies ∈ effects)
    {held : Held Stream Request Reply} (member : held ∈ replies) :
    Justified m t.disk held ∧ held.cover ≤ t.gate.published := by
  have old := holds_justified m reachable
  cases transition with
  | plan =>
    refine ⟨?_, Gate.release_requires_published_cover released member⟩
    rcases List.mem_append.mp (Gate.released_origin _ _ released member) with kept | new
    · exact append_justified m _ _ (old _ kept)
    · exact (planned_facts m _ _ new).1
  | complete =>
    refine ⟨old _ ?_, Gate.release_requires_published_cover released member⟩
    simpa only [completion_newlyHeld, List.append_nil] using Gate.released_origin _ _ released member
  | restart => simp at released
  | checkpoint => simp at released

theorem step_extends (m : Interpreter Image Request Reply)
    {s t : State Stream Image Request Reply} {event : Event Stream Request} {effects}
    (reachable : Reachable m s) (step : Next m s event t effects) :
    Extends s.disk t.disk s.gate.published t.gate.published := by
  obtain ⟨order, written⟩ := positions_ordered m reachable
  have pub := Nat.le_trans (Nat.le_trans order.published order.pending) (Nat.le_trans order.synced written)
  cases step with
  | plan =>
    refine ⟨rfl, ?_⟩
    change s.disk.log.take s.gate.published <+: (s.disk.log ++ _).take _
    simp only [State.extend]
    rw [(Gate.planned_keeps_positions _ _ _).1, List.take_append_of_le_length pub]
    exact List.prefix_rfl
  | complete =>
    exact ⟨rfl, List.take_prefix_take_left (Gate.positions_monotone order _).1⟩
  | restart choice =>
    refine ⟨rfl, ?_⟩
    simp only [State.boot, Gate.recovered, Journal.append, List.take_length, Journal.recover]
    exact (List.take_prefix_take_left (choice.published_le order)).trans (List.prefix_append _ _)
  | checkpoint => exact .refl _ _

theorem later_extends (m : Interpreter Image Request Reply)
    {s t : State Stream Image Request Reply} (reachable : Reachable m s) (later : Later m s t) :
    Reachable m t ∧ Extends s.disk t.disk s.gate.published t.gate.published := by
  induction later with
  | refl => exact ⟨reachable, .refl _ _⟩
  | step _ transition ih => exact ⟨.step ih.1 transition, ih.2.trans (step_extends m ih.1 transition)⟩

/-- DU6 for the concrete gate trace. The statement protects the image at the
    response's cover against every later restart, publication, and checkpoint. -/
theorem released_survives (m : Interpreter Image Request Reply)
    {s t u : State Stream Image Request Reply} {event : Event Stream Request} {effects}
    (reachable : Reachable m s) (step : Next m s event t effects) (later : Later m t u)
    {replies : List (Held Stream Request Reply)} (released : Gate.Effect.release replies ∈ effects)
    {held : Held Stream Request Reply} (member : held ∈ replies) :
    image m u.disk u.gate.published held.reply.stream = m.gone ∨
    ∃ suffix, u.disk.log.take u.gate.published = t.disk.log.take held.cover ++ suffix ∧
      image m u.disk u.gate.published held.reply.stream = replay m held.reply.stream (image m t.disk held.cover held.reply.stream) suffix := by
  have covered := (cover_is_dependency m reachable step released member).2
  have keep := (later_extends m (.step reachable step) later).2
  have fromCover : Extends t.disk t.disk held.cover t.gate.published :=
    ⟨rfl, List.take_prefix_take_left covered⟩
  rcases released_replies_survive m held.reply.stream (fromCover.trans keep) with gone | ⟨tail, rows, exactImage⟩
  · exact Or.inl gone
  · exact Or.inr ⟨tail, rows, exactImage⟩

/-- DU12 across the whole engine trace, including old and new crash markers. -/
theorem published_loss_is_absorbing (m : Interpreter Image Request Reply)
    {s t : State Stream Image Request Reply} (reachable : Reachable m s) (later : Later m s t)
    (stream : Stream) (lost : image m s.disk s.gate.published stream = m.gone) :
    image m t.disk t.gate.published stream = m.gone :=
  gone_absorbing m stream (later_extends m reachable later).2 lost

/-- DU13. A decision made on `Gone` is silent about authority and is released
    only when that lost image is itself in the published prefix. -/
theorem loss_before_service (m : Interpreter Image Request Reply)
    {s t : State Stream Image Request Reply} {event : Event Stream Request} {effects}
    (reachable : Reachable m s) (step : Next m s event t effects)
    {replies : List (Held Stream Request Reply)} (released : Gate.Effect.release replies ∈ effects)
    {held : Held Stream Request Reply} (member : held ∈ replies)
    (gone : image m t.disk held.reply.readAt held.reply.stream = m.gone) :
    held.reply.value = m.goneReply held.reply.request ∧ image m t.disk t.gate.published held.reply.stream = m.gone := by
  obtain ⟨⟨beforeCover, _, _, decision⟩, covered⟩ := cover_is_dependency m reachable step released member
  refine ⟨decision.trans (congrArg Prod.snd (gone_silent m _ gone)), ?_⟩
  exact gone_absorbing m _ ⟨rfl, List.take_prefix_take_left (Nat.le_trans (Nat.le_of_lt beforeCover) covered)⟩ gone

end Logkeeper.Kernel.Durable.Engine
