import Logkeeper.Kernel.Durable.Engine

namespace Logkeeper.Kernel.Durable.Atomic

set_option warningAsError true

open Disk Engine

variable {Stream Image Request Reply : Type} [DecidableEq Stream]

inductive Action (Stream Request Reply : Type) where
  | deliver (stream : Stream) (request : Request) (reply : Reply)
  | lose (stream : Stream)
  | restart
  deriving Repr, DecidableEq

def applyImages (m : Interpreter Image Request Reply) (images : Stream → Image)
    (row : Row Stream Request) : Stream → Image := fun stream => applyRow m stream (images stream) row

def actionFor (m : Interpreter Image Request Reply) (images : Stream → Image) :
    Row Stream Request → Action Stream Request Reply
  | (stream, .request request) => .deliver stream request (m.decide (images stream) request).2
  | (stream, .lose) => .lose stream

/-- The keeper-local part of System, with the packet produced by Deliver in the
    action label. The system adapter supplies the selected request in the network. -/
inductive Step (m : Interpreter Image Request Reply) :
    (Stream → Image) → Action Stream Request Reply → (Stream → Image) → Prop
  | deliver (images) (stream) (request) : Step m images
      (.deliver stream request (m.decide (images stream) request).2)
      (applyImages m images (stream, .request request))
  | lose (images) (stream) : Step m images (.lose stream) (applyImages m images (stream, .lose))
  | restart (images) : Step m images .restart images

inductive Path (m : Interpreter Image Request Reply) : (Stream → Image) →
    List (Action Stream Request Reply) → (Stream → Image) → Prop
  | refl (images) : Path m images [] images
  | cons {images after ending action later} : Step m images action after →
      Path m after later ending → Path m images (action :: later) ending

theorem Path.append {m : Interpreter Image Request Reply} {a b c : Stream → Image} {xs ys}
    (first : Path m a xs b) (second : Path m b ys c) : Path m a (xs ++ ys) c := by
  induction first with
  | refl => exact second
  | cons step _ ih => exact .cons step (ih second)

def commands (m : Interpreter Image Request Reply) (images : Stream → Image) :
    List (Row Stream Request) → List (Action Stream Request Reply)
  | [] => []
  | row :: rest => actionFor m images row :: commands m (applyImages m images row) rest

def replayImages (m : Interpreter Image Request Reply) (images : Stream → Image)
    (log : List (Row Stream Request)) : Stream → Image := fun stream => replay m stream (images stream) log

theorem commands_execute (m : Interpreter Image Request Reply) (images : Stream → Image)
    (rows : List (Row Stream Request)) :
    Path m images (commands m images rows) (replayImages m images rows) := by
  induction rows generalizing images with
  | nil => exact .refl _
  | cons row rest ih =>
    obtain ⟨stream, mutation⟩ := row
    cases mutation with
    | request req => exact .cons (.deliver _ _ _) (ih _)
    | lose => exact .cons (.lose _ _) (ih _)

theorem replay_images_append (m : Interpreter Image Request Reply) (base : Stream → Image)
    (first last : List (Row Stream Request)) :
    replayImages m base (first ++ last) = replayImages m (replayImages m base first) last := by
  funext stream
  exact replay_append _ _ _ _ _

theorem deliver_at_published_command (m : Interpreter Image Request Reply)
    (base : Stream → Image) (rows : List (Row Stream Request)) (index : Nat)
    {stream : Stream} {request : Request} (atIndex : rows[index]? = some (stream, .request request)) :
    (commands m base rows)[index]? = some
      (.deliver stream request (m.decide (replay m stream (base stream) (rows.take index)) request).2) := by
  induction rows generalizing base index with
  | nil => simp at atIndex
  | cons row rest ih =>
    cases index with
    | zero =>
      simp only [List.getElem?_cons_zero, Option.some.injEq] at atIndex
      subst row
      rfl
    | succ index =>
      simp only [List.getElem?_cons_succ] at atIndex
      exact ih (applyImages m base row) index atIndex

def absorb (m : Interpreter Image Request Reply) (s : State Stream Image Request Reply) : Stream → Image :=
  image m s.disk s.gate.published

def outputs (effects : List (Effect Stream Request Reply)) : List (Held Stream Request Reply) :=
  effects.flatMap fun effect => match effect with | .release replies => replies | _ => []

theorem released_packet_matches_new_deliver (m : Interpreter Image Request Reply)
    {s t : State Stream Image Request Reply} {e : Event Stream Request} {effects}
    (reachable : Reachable m s) (step : Next m s e t effects)
    (base : s.disk.base = t.disk.base) {extra : List (Row Stream Request)}
    (published : s.disk.log.take s.gate.published ++ extra = t.disk.log.take t.gate.published)
    {held : Held Stream Request Reply} (released : held ∈ outputs effects) :
    (commands m (absorb m s) extra)[held.reply.readAt - s.gate.published]? =
      some (.deliver held.reply.stream held.reply.request held.reply.value) := by
  obtain ⟨effect, member, release⟩ := List.mem_flatMap.mp released
  cases effect <;> try simp at release
  case release replies =>
    obtain ⟨⟨read, _, row, value⟩, covered⟩ := cover_is_dependency m reachable step member release
    have afterFrontier := released_reads_after_frontier m reachable step member release
    have beforePublish := Nat.lt_of_lt_of_le read covered
    obtain ⟨ordered, written⟩ := positions_ordered m reachable
    have stable : s.gate.published ≤ s.disk.log.length :=
      Nat.le_trans ordered.published (Nat.le_trans ordered.pending (Nat.le_trans ordered.synced written))
    let prior := s.disk.log.take s.gate.published
    have width : prior.length = s.gate.published := by simp [prior, List.length_take, stable]
    have recorded : (prior ++ extra)[held.reply.readAt]? = some (held.reply.stream, .request held.reply.request) := by
      rw [published]
      simpa [List.getElem?_take, beforePublish] using row
    have coveredRead : prior.length ≤ held.reply.readAt := width ▸ afterFrontier
    rw [List.getElem?_append_right coveredRead] at recorded
    have packet := deliver_at_published_command m (absorb m s) extra _ recorded
    have readImage : image m t.disk held.reply.readAt held.reply.stream =
        replay m held.reply.stream (absorb m s held.reply.stream)
          (extra.take (held.reply.readAt - prior.length)) := by
      have takePrefix : (t.disk.log.take t.gate.published).take held.reply.readAt =
          t.disk.log.take held.reply.readAt := by
        simp [List.take_take, Nat.min_eq_left (Nat.le_of_lt beforePublish)]
      have prefixDecomp : t.disk.log.take held.reply.readAt =
          prior ++ extra.take (held.reply.readAt - prior.length) := by
        rw [← takePrefix, ← published]
        rw [List.take_append, List.take_of_length_le coveredRead]
      rw [image, prefixDecomp, ← base, replay_append]
      rfl
    simpa [width, value, readImage] using packet

def schedule (m : Interpreter Image Request Reply) (s t : State Stream Image Request Reply)
    (event : Event Stream Request) : List (Action Stream Request Reply) :=
  match event with
  | .restart ending lost =>
    let rows := (s.disk.log.take ending).drop s.gate.published
    let recovered := replayImages m (absorb m s) rows
    commands m (absorb m s) rows ++ [.restart] ++
      commands m recovered (lost.map fun stream => (stream, .lose))
  | _ => commands m (absorb m s) ((t.disk.log.take t.gate.published).drop s.gate.published)

structure Simulation (m : Interpreter Image Request Reply) (s t : State Stream Image Request Reply)
    (event : Event Stream Request) (effects : List (Effect Stream Request Reply)) : Prop where
  steps : Path m (absorb m s) (schedule m s t event) (absorb m t)
  emitted : ∀ held ∈ outputs effects,
    (schedule m s t event)[held.reply.readAt - s.gate.published]? =
      some (.deliver held.reply.stream held.reply.request held.reply.value)

/-- An abstract transition follows every I/O completion and publication.
    Appending a speculative group, and replacing its checkpoint representation,
    are stutters. A boot can keep a renamed suffix, then restarts and loses only
    the streams whose authenticated routes were damaged. -/
theorem step_simulates (m : Interpreter Image Request Reply)
    {s t : State Stream Image Request Reply} {event : Event Stream Request} {effects}
    (reachable : Reachable m s) (transition : Next m s event t effects) :
    Simulation m s t event effects := by
  obtain ⟨sameBase, extra, publish⟩ := step_extends m reachable transition
  obtain ⟨order, written⟩ := positions_ordered m reachable
  have covered : s.gate.published ≤ s.disk.log.length :=
    Nat.le_trans order.published (Nat.le_trans order.pending (Nat.le_trans order.synced written))
  have width : (s.disk.log.take s.gate.published).length = s.gate.published := by
    simp [List.length_take, covered]
  have splitSuffix : (t.disk.log.take t.gate.published).drop s.gate.published = extra := by
    rw [← publish]
    simpa only [width] using (List.drop_left (l₁ := s.disk.log.take s.gate.published) (l₂ := extra))
  have after : absorb m t = replayImages m (absorb m s) extra := by
    unfold absorb image
    rw [← publish, ← sameBase]
    exact replay_images_append _ _ _ _
  have normalPath := after ▸ commands_execute m (absorb m s) extra
  have normalOutputs (held) := released_packet_matches_new_deliver m reachable transition sameBase publish
    (held := held)
  cases transition with
  | restart renamed =>
    rename_i ending lost
    obtain ⟨tail, split⟩ := List.take_prefix_take_left (l := s.disk.log) (renamed.published_le order)
    have takeSuffix : (s.disk.log.take ending).drop s.gate.published = tail := by
      rw [← split]
      simpa only [width] using (List.drop_left (l₁ := s.disk.log.take s.gate.published) (l₂ := tail))
    let recovered := replayImages m (absorb m s) tail
    let losses : List (Row Stream Request) := lost.map fun stream => (stream, .lose)
    have endImage : absorb m (s.boot ending lost) = replayImages m recovered losses := by
      funext stream
      change replay m stream (s.disk.base stream)
        ((s.disk.log.take ending ++ losses).take (s.disk.log.take ending ++ losses).length) = _
      rw [List.take_length, ← split, replay_append, replay_append]
      rfl
    constructor
    · rw [schedule, takeSuffix, endImage]
      simpa [List.append_assoc] using
        (commands_execute m (absorb m s) tail).append
          (.cons (.restart recovered) (commands_execute m recovered losses))
    · simp [outputs]
  | _ =>
    constructor
    · simpa only [schedule, splitSuffix] using normalPath
    · simpa only [schedule, splitSuffix] using normalOutputs

end Logkeeper.Kernel.Durable.Atomic
