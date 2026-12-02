import Logkeeper.Contract.History

namespace Logkeeper.Contract

/-- The caller-visible input to the protocol-to-contract proof. -/
structure Observed where
  limits : Limits
  calls : History

/-- One attributed cut of the final execution. An append can have several cuts, with each
    successful put attributed to the call that issued it. Retries and observations also
    have cuts, even though they may leave the committed state unchanged. -/
structure KernelFrame where
  point : Nat
  /-- Break endpoint ties when one publication commits several entries at once. -/
  ordinal : Nat
  before : Node
  after : Node
  earlierQueues : List Work
  work : Work
  atom : Atom
  rest : List Atom
  laterQueues : List Work

def KernelFrame.Structural (frame : KernelFrame) : Prop :=
  frame.before.remaining = frame.earlierQueues ++ frame.work :: frame.laterQueues ∧
  frame.work.atoms = frame.atom :: frame.rest ∧
  frame.after = Node.after frame.after.state (max frame.before.time frame.work.call.invocation)
    frame.earlierQueues.reverse frame.work frame.rest frame.laterQueues

/-- The event tape is a projection of the final execution. Its chronology and work
    attribution are independent of whether the operation at each cut is admissible. -/
inductive KernelTape : Node → List KernelFrame → Node → Prop
  | nil (n : Node) : KernelTape n [] n
  | cons {frame frames final} : frame.Structural →
      KernelTape frame.after frames final → KernelTape frame.before (frame :: frames) final

def KernelFrame.Effective (frame : KernelFrame) : Prop :=
  match frame.work.call.op, frame.work.call.result with
  | .mut _, .ok _ => True
  | .mut _, .err reason => (Response.err reason).unknown = true
  | .obs _, _ => False

def KernelFrame.Observation (frame : KernelFrame) : Prop :=
  ∃ obs, frame.work.call.op = .obs obs

def KernelFrame.DefiniteRefusal (frame : KernelFrame) : Prop :=
  ∃ op reason, frame.work.call.op = .mut op ∧ frame.work.call.result = .err reason ∧
    (Response.err reason).unknown = false

def KernelFrame.Ordinary (x : Observed) (frame : KernelFrame) : Prop :=
  ordinary x.limits x.calls frame.before.state frame.work.call frame.atom =
    some frame.after.state ∧
  (∀ lower, frame.before.state.adoptingBefore = some lower →
    frame.work.call.sealEpoch.any (fun e => Nat.blt lower e) = true ∧
      frame.after.state.adoptingBefore = none)

def KernelFrame.Adopted (x : Observed) (frame : KernelFrame) : Prop :=
  adopted x.limits frame.before.state frame.work.call frame.atom = some frame.after.state

/-- Kernel laws connect each attributed cut to the same committed bytes, floor, seal and
    terminal state. The point witnesses belong to the concrete execution. Projection needs
    both an attribution for each actual effect and a cut for every mandatory call, including
    no-op mutations. These are separate obligations because individual reply witnesses may
    otherwise pick incompatible cuts. -/
structure KernelLaws (x : Observed) where
  committed : Nat × Nat → List Record
  floorAt : Nat × Nat → Lsn
  sealAt : Nat × Nat → Option (Epoch × Holder)
  endAt : Nat × Nat → Option Lsn
  frames : List KernelFrame
  final : Node
  wellFormed : wellFormed x.calls = true
  tape : KernelTape (initial x.limits x.calls) frames final
  coversCalls : final.finished = true
  chronological : frames.Pairwise (fun left right =>
    left.point < right.point ∨ (left.point = right.point ∧ left.ordinal < right.ordinal))
  cut : ∀ frame ∈ frames,
    let cutPoint := (frame.point, frame.ordinal)
    frame.after.state.stream.log = committed cutPoint ∧
    frame.after.state.stream.floor = floorAt cutPoint ∧
    frame.after.state.stream.sealed = sealAt cutPoint ∧
    frame.after.state.stream.ended = endAt cutPoint
  finalCut : Nat × Nat
  finalProjection :
    final.state.stream.log = committed finalCut ∧
    final.state.stream.floor = floorAt finalCut ∧
    final.state.stream.sealed = sealAt finalCut ∧
    final.state.stream.ended = endAt finalCut
  okWithin : ∀ frame ∈ frames,
    frame.before.time ≤ frame.point ∧ frame.work.call.invocation ≤ frame.point ∧
    (frame.work.call.result.unknown = false → frame.point ≤ frame.work.call.response)
  holderOrAdopted : ∀ frame ∈ frames, frame.Effective → frame.Ordinary x ∨ frame.Adopted x
  definite : ∀ frame ∈ frames, frame.DefiniteRefusal → frame.Ordinary x
  fenceHint : ∀ call ∈ x.calls, ∀ m e, call.op = .mut m → m.epoch = some e →
    Logkeeper.Contract.fenceHint x.calls call e = true
  shadow : ∀ frame ∈ frames, frame.Observation → frame.Ordinary x

theorem KernelFrame.categories (frame : KernelFrame) :
    frame.Effective ∨ frame.DefiniteRefusal ∨ frame.Observation := by
  cases ho : frame.work.call.op with
  | obs obs => exact .inr (.inr ⟨obs, ho⟩)
  | «mut» mutation =>
    cases hr : frame.work.call.result with
    | ok value => exact .inl (by simp [KernelFrame.Effective, ho, hr])
    | err reason =>
      cases h : (Response.err reason).unknown with
      | false => exact .inr (.inl ⟨mutation, reason, ho, hr, h⟩)
      | true => exact .inl (by simp [KernelFrame.Effective, ho, hr, h])

theorem KernelFrame.Ordinary.mem_actions {x frame} (h : KernelFrame.Ordinary x frame) :
    frame.after.state ∈ actions x.limits x.calls frame.before.state frame.work.call frame.atom := by
  apply List.mem_append_left
  cases pending : frame.before.state.adoptingBefore with
  | none => simp [h.1]
  | some lower =>
    obtain ⟨higher, closed⟩ := h.2 lower pending
    simp [higher, h.1, closed]

theorem KernelFrame.Adopted.mem_actions {x frame} (h : KernelFrame.Adopted x frame) :
    frame.after.state ∈ actions x.limits x.calls frame.before.state frame.work.call frame.atom := by
  apply List.mem_append_right
  simp [KernelFrame.Adopted] at h
  simp [h]

private theorem frame_to_step {x} (laws : KernelLaws x) {frame} (member : frame ∈ laws.frames)
    (shape : frame.Structural) : ∃ move, Placed x.limits x.calls frame.before move frame.after := by
  obtain ⟨since, invoked, responded⟩ := laws.okWithin frame member
  have lower := Nat.le_max_right frame.before.time frame.work.call.invocation
  have upper : max frame.before.time frame.work.call.invocation ≤ frame.point :=
    Nat.max_le.mpr ⟨since, invoked⟩
  have window : inWindow (max frame.before.time frame.work.call.invocation) frame.work.call = true := by
    simp only [inWindow, Bool.and_eq_true, Nat.ble_eq, Bool.or_eq_true]
    refine ⟨lower, ?_⟩
    cases h : frame.work.call.result.unknown with
    | true => exact .inl rfl
    | false => exact .inr (Nat.le_trans upper (responded h))
  have effect : frame.after.state ∈ actions x.limits x.calls frame.before.state frame.work.call frame.atom := by
    rcases frame.categories with effective | refused | observation
    · exact (laws.holderOrAdopted frame member effective).elim
        KernelFrame.Ordinary.mem_actions KernelFrame.Adopted.mem_actions
    · exact (laws.definite frame member refused).mem_actions
    · exact (laws.shadow frame member observation).mem_actions
  exact ⟨_, shape.2.2.symm ▸ Placed.take frame.earlierQueues frame.laterQueues shape.1 shape.2.1 window effect⟩

private theorem tape_to_trace {x} (laws : KernelLaws x) {node frames final}
    (tape : KernelTape node frames final) (included : ∀ frame ∈ frames, frame ∈ laws.frames) :
    ∃ placements, Trace x.limits x.calls node placements final := by
  induction tape with
  | nil => exact ⟨[], .nil _⟩
  | cons shape _ ih =>
    obtain ⟨move, first⟩ := frame_to_step laws (included _ (by simp)) shape
    obtain ⟨moves, rest⟩ := ih (fun frame h => included frame (List.mem_cons_of_mem _ h))
    exact ⟨move :: moves, .cons first rest⟩

/-- CR1. Project the final attributed tape into a legal history. Adoption keeps the same
    committed prefix and requires a later successful seal to close its block. -/
theorem kernel_refines_contract {x : Observed} (laws : KernelLaws x) :
    Linearizable x.limits x.calls := by
  obtain ⟨_, trace⟩ := tape_to_trace laws laws.tape (fun _ h => h)
  exact ⟨laws.wellFormed, trace.schedule laws.coversCalls⟩

/-- Refusals returned by aggregating keeper replies. A fence vote records its
    reason here. The kernel selects and carries the winning promise separately. -/
inductive AggregatedRefusal where
  | fenced
  | unauthorized
  | ended (size : Lsn)
  deriving DecidableEq

def AggregatedRefusal.endSize : AggregatedRefusal → Option Lsn
  | .ended size => some size
  | _ => none

/-- The classifier's scalar evidence for a definite contract error. -/
def RefusalTally {Keeper : Type} (members : List Keeper)
    (reply : Keeper → Option AggregatedRefusal) : AggregatedRefusal → Prop
  | .ended size => members.findSome? (fun keeper => (reply keeper).bind AggregatedRefusal.endSize) =
      some size
  | reason => members.length / 2 + 1 ≤ members.countP (fun keeper => decide (reply keeper = some reason))

/-- An ordinary refusal needs distinct voters agreeing on its reason.
    Ended needs one configured keeper with that size in its committed prefix. -/
def RefusalEvidence {Keeper : Type} (members : List Keeper)
    (reply : Keeper → Option AggregatedRefusal) (committedEnd : Keeper → Option Lsn) :
    AggregatedRefusal → Prop
  | .ended size => ∃ keeper ∈ members,
      reply keeper = some (.ended size) ∧ committedEnd keeper = some size
  | reason => ∃ voters : List Keeper, voters.Nodup ∧ voters ⊆ members ∧
      members.length < 2 * voters.length ∧ ∀ keeper ∈ voters, reply keeper = some reason

private theorem refusal_quorum {Keeper : Type} {members : List Keeper}
    {reply : Keeper → Option AggregatedRefusal} {reason : AggregatedRefusal}
    (distinct : members.Nodup)
    (tally : members.length / 2 + 1 ≤ members.countP (fun keeper => decide (reply keeper = some reason))) :
    ∃ voters : List Keeper, voters.Nodup ∧ voters ⊆ members ∧
      members.length < 2 * voters.length ∧ ∀ keeper ∈ voters, reply keeper = some reason := by
  let voters := members.filter (fun keeper => decide (reply keeper = some reason))
  have selected : voters.Sublist members := List.filter_sublist
  have count : voters.length = members.countP (fun keeper => decide (reply keeper = some reason)) :=
    List.countP_eq_length_filter.symm
  refine ⟨voters, selected.nodup distinct, selected.subset, ?_, ?_⟩
  · omega
  · intro keeper present
    exact of_decide_eq_true (List.mem_filter.mp present).2

/-- CR2. A definite result of the linked outcome classifier has a quorum of
    matching refusal reasons or a terminal reply backed by a committed End. -/
theorem definite_classification {Keeper : Type} {members : List Keeper}
    {reply : Keeper → Option AggregatedRefusal} {committedEnd : Keeper → Option Lsn}
    {reason : AggregatedRefusal} (distinct : members.Nodup)
    (terminalSound : ∀ keeper ∈ members, ∀ size, reply keeper = some (.ended size) →
      committedEnd keeper = some size)
    (tally : RefusalTally members reply reason) : RefusalEvidence members reply committedEnd reason := by
  cases reason with
  | fenced => exact refusal_quorum distinct tally
  | unauthorized => exact refusal_quorum distinct tally
  | ended size =>
    change (members.findSome? (fun keeper => (reply keeper).bind AggregatedRefusal.endSize)) =
      some size at tally
    obtain ⟨prior, keeper, later, membersEq, terminal, _⟩ := List.findSome?_eq_some_iff.mp tally
    have present : keeper ∈ members := by simp [membersEq]
    have ended : reply keeper = some (.ended size) := by
      cases received : reply keeper with
      | none => simp [received] at terminal
      | some refusal =>
        cases refusal <;> simp_all [AggregatedRefusal.endSize]
    exact ⟨keeper, present, ended, terminalSound keeper present size ended⟩

#print axioms definite_classification

end Logkeeper.Contract
