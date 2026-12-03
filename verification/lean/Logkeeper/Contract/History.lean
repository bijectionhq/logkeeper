import Logkeeper.Contract.Spec

namespace Logkeeper.Contract

inductive Op where
  | mut (op : Mut)
  | obs (op : Obs)
  deriving Repr, DecidableEq, BEq, Hashable

structure Call where
  session : Session
  invocation : Nat
  response : Nat
  op : Op
  result : Response
  deriving Repr, DecidableEq, BEq, Hashable

abbrev History := List Call

def Call.sealEpoch (c : Call) : Option Epoch :=
  match c.op with
  | .mut (.seal epoch _) => some epoch
  | _ => none

def Call.mustPlace (c : Call) : Bool :=
  match c.op with
  | .obs _ => true
  | .mut _ => !c.result.unknown

def Call.acknowledges (c : Call) : Option Lsn :=
  match c.op, c.result with
  | .mut (.append ..), .ok (.position last) => some last
  | _, _ => none

def ackLower (history : History) (c : Call) : Lsn :=
  history.foldl (fun lower other =>
    if other.response < c.invocation then max lower (other.acknowledges.getD 0) else lower) 0

def fenceHint (history : History) (c : Call) (epoch : Epoch) : Bool :=
  match c.result with
  | .err (.fenced current tenure) =>
    Nat.ble epoch current && history.any (fun attempt =>
      decide (attempt.sealEpoch = some current ∧ attempt.session.holder.tenure = tenure) &&
        Nat.blt attempt.invocation c.response)
  | _ => true

theorem fenceHint_sound {history call epoch current tenure}
    (result : call.result = .err (.fenced current tenure))
    (valid : fenceHint history call epoch = true) :
    epoch ≤ current ∧ ∃ attempt ∈ history, attempt.sealEpoch = some current ∧
      attempt.session.holder.tenure = tenure ∧ attempt.invocation < call.response := by
  simp only [fenceHint, result, Bool.and_eq_true, Nat.ble_eq] at valid
  obtain ⟨attempt, member, seen⟩ := List.any_eq_true.mp valid.2
  simp only [Bool.and_eq_true, decide_eq_true_eq, Nat.blt_eq] at seen
  exact ⟨valid.1, attempt, member, seen.1.1, seen.1.2, seen.2⟩

inductive Atom where
  | whole
  | acknowledge
  | put (epoch : Epoch) (position : Lsn) (bytes : Bytes)
  deriving Repr, DecidableEq, BEq, Hashable

/-- Each call has a private queue. Only its first unplaced atom is enabled. -/
structure Work where
  index : Nat
  call : Call
  atoms : List Atom
  deriving Repr, DecidableEq, BEq, Hashable

def splitCall (limits : Limits) (call : Call) : List Atom :=
  match call.op with
  | .mut (.append epoch position records) =>
    if call.result.unknown then
      if Spec.argOk limits position records then
        (records.zipIdx position).map (fun (bytes, pos) => .put epoch pos bytes)
      else []
    else if call.acknowledges.isSome then
      if Spec.argOk limits position records then
        (records.zipIdx position).map (fun (bytes, pos) => .put epoch pos bytes) ++ [.acknowledge]
      else [.acknowledge]
    else [.whole]
  | _ => [.whole]

def split (limits : Limits) (history : History) : List Work :=
  (history.zipIdx).map (fun (call, index) => ⟨index, call, splitCall limits call⟩)

structure State where
  stream : Stream := .absent
  installed : List (Epoch × Holder) := []
  returnedEpoch : Option Epoch := none
  adoptingBefore : Option Epoch := none
  deriving Repr, DecidableEq, BEq, Hashable

def State.install (state : State) (next : Stream) (call : Call) : State :=
  match call.sealEpoch, next.sealed with
  | some epoch, some installed =>
    { state with
      stream := next
      installed := installed :: state.installed
      returnedEpoch := if call.result.unknown then state.returnedEpoch
        else some (max (state.returnedEpoch.getD 0) epoch)
      adoptingBefore := none }
  | _, _ => { state with stream := next }

def State.overrideHolder (state : State) (epoch : Epoch) (holder : Holder) : Stream :=
  match state.stream with
  | .absent => .absent
  | .live l => .live { l with sealed := some (epoch, holder) }

def State.restoreHolder (state : State) (next : Stream) : Stream :=
  match next with
  | .absent => .absent
  | .live l => .live { l with sealed := state.stream.sealed }

def State.canAdopt (state : State) (call : Call) (epoch : Epoch) : Bool :=
  call.result.unknown &&
  state.installed.any (fun installed => decide (installed = (epoch, call.session.holder))) &&
  (state.returnedEpoch.all (fun e => Nat.ble e epoch))

def Call.adoptionEpoch (call : Call) : Option Epoch :=
  match call.op with
  | .mut (.append e ..) | .mut (.trim e _) | .mut (.endStream e _) => some e
  | _ => none

def acknowledgedRecords (stream : Stream) (epoch : Epoch) (position : Lsn)
    (records : List Bytes) : Bool :=
  decide (((stream.log.drop (position - 1)).take records.length) = records.map (epoch, ·))

def observationAck (history : History) (call : Call) (obs : Obs) : Bool :=
  match obs, call.result with
  | .head _, .ok (.view v) => Nat.ble (ackLower history call) v.head
  | _, _ => true

def mutationAck (history : History) (call : Call) (op : Mut) (value : Value) : Bool :=
  match op, value with
  | .seal _ _, .position head => Nat.ble (ackLower history call) head
  | _, _ => true

def ackResult (limits : Limits) (state : State) (call : Call) : Bool :=
  match call.op, call.result with
  | .mut (.append epoch position records), .ok (.position last) =>
    Spec.argOk limits position records && Nat.blt 0 position &&
      last == position + records.length - 1 &&
      acknowledgedRecords state.stream epoch position records
  | _, _ => false

def guarded (condition : Bool) (state : State) : Option State :=
  if condition then some state else none

theorem guarded_eq_some {condition state next} :
    guarded condition state = some next ↔ condition = true ∧ state = next := by
  cases condition <;> simp [guarded]

/-- Ordinary split puts inherit the acknowledgement of their parent and check the whole batch's
    argument limits at split time. A definite refusal always remains a whole, inert call. -/
def ordinary (limits : Limits) (history : History) (state : State) (call : Call)
    (atom : Atom) : Option State :=
  match atom with
  | .put epoch position bytes =>
    ((Spec.put limits state.stream call.session epoch position bytes).success).map fun (_, next) =>
      { state with stream := next }
  | .acknowledge => guarded (ackResult limits state call) state
  | .whole =>
    match call.op with
    | .obs op =>
      guarded (observationAck history call op &&
        Spec.permits state.stream state.installed call.session op call.result) state
    | .mut op =>
      let decision := Spec.decide limits state.stream call.session op
      match call.result with
      | .ok value =>
        match decision.success with
        | some (expected, next) =>
          guarded (Decidable.decide (value = expected) && mutationAck history call op value)
            (state.install next call)
        | none => none
      | .err reason =>
        if (Response.err reason).unknown then
          decision.success.map fun (_, next) => state.install next call
        else
          let refusal := decision.refusals.any (Refusal.matches state.stream.head reason) ||
            match reason with
            | .active quietMs => Spec.permitsActive state.stream call.session op quietMs
            | _ => false
          guarded (refusal && (op.epoch.all fun e => fenceHint history call e)) state

def adoptionDecision (limits : Limits) (stream : Stream) (call : Call) (atom : Atom) : Decision :=
  match atom with
  | .put e position bytes => Spec.put limits stream call.session e position bytes
  | .acknowledge => ⟨[], none⟩
  | .whole => match call.op with
    | .mut op => Spec.decide limits stream call.session op
    | .obs _ => ⟨[], none⟩

def adopted (limits : Limits) (state : State) (call : Call) (atom : Atom) : Option State :=
  match call.adoptionEpoch with
  | none => none
  | some epoch =>
    if state.canAdopt call epoch then
      let overridden := state.overrideHolder epoch call.session.holder
      (adoptionDecision limits overridden call atom).success.map fun (_, next) =>
        { state with stream := state.restoreHolder next
                     adoptingBefore := some (max (state.adoptingBefore.getD 0) epoch) }
    else none

/-- Once adoption begins, the only ordinary step allowed is the higher successful seal that
    closes the adoption block. No observation can see a temporary holder override. -/
def actions (limits : Limits) (history : History) (state : State) (call : Call)
    (atom : Atom) : List State :=
  let normal := match state.adoptingBefore with
    | none => ordinary limits history state call atom
    | some lower =>
      if call.sealEpoch.any (fun epoch => Nat.blt lower epoch) then
        (ordinary limits history state call atom).filter (fun next => next.adoptingBefore.isNone)
      else none
  normal.toList ++ (adopted limits state call atom).toList

structure Node where
  state : State := {}
  time : Nat := 0
  remaining : List Work := []
  deriving Repr, DecidableEq, Hashable

instance : BEq Node where
  beq a b := decide (a = b)

instance : LawfulBEq Node where
  eq_of_beq := of_decide_eq_true
  rfl := decide_eq_true rfl

def initial (limits : Limits) (history : History) : Node :=
  { remaining := split limits history }

def Node.finished (node : Node) : Bool :=
  node.state.adoptingBefore.isNone &&
  node.remaining.all (fun work => work.atoms.isEmpty || !work.call.mustPlace)

def inWindow (time : Nat) (call : Call) : Bool :=
  Nat.ble call.invocation time && (call.result.unknown || Nat.ble time call.response)

def Node.after (state : State) (time : Nat) (before : List Work)
    (work : Work) (rest : List Atom) (after : List Work) : Node :=
  ⟨state, time, before.reverse ++ { work with atoms := rest } :: after⟩

/-- Expose the next enabled atom from each call without an index or word-size bound. -/
def nextFrom (limits : Limits) (history : History) (node : Node)
    (before : List Work) : List Work → List Node
  | [] => []
  | work :: after =>
    let later := nextFrom limits history node (work :: before) after
    let time := max node.time work.call.invocation
    match work.atoms with
    | [] => later
    | atom :: rest =>
      if inWindow time work.call then
        (actions limits history node.state work.call atom).map
          (fun state => Node.after state time before work rest after) ++ later
      else later

def successors (limits : Limits) (history : History) (node : Node) : List Node :=
  nextFrom limits history node [] node.remaining

def Node.pending (node : Node) : Nat :=
  (node.remaining.map (fun work => work.atoms.length)).sum

def wellFormed (history : History) : Bool :=
  history.all (fun call => Nat.ble call.invocation call.response)

/-- A finite schedule from a node. Rules use the earliest point in each admissible interval.
    On a fixed order this choice minimizes every subsequent point. -/
inductive Schedule (limits : Limits) (history : History) : Node → Prop
  | done {node} : node.finished = true → Schedule limits history node
  | step {node next} : next ∈ successors limits history node →
      Schedule limits history next → Schedule limits history node

def Linearizable (limits : Limits) (history : History) : Prop :=
  wellFormed history = true ∧ Schedule limits history (initial limits history)

structure Placement where
  index : Nat
  call : Call
  atom : Atom
  time : Nat
  deriving Repr, DecidableEq

/-- A labeled transition exposes which atom was consumed. The declarative rule
    uses the entire remaining queue and does not rely on the search's iterations. -/
inductive Placed (limits : Limits) (history : History) : Node → Placement → Node → Prop
  | take {node nextState work atom rest} (before after : List Work) :
      node.remaining = before ++ work :: after →
      work.atoms = atom :: rest →
      inWindow (max node.time work.call.invocation) work.call = true →
      nextState ∈ actions limits history node.state work.call atom →
      Placed limits history node
        ⟨before.length, work.call, atom, max node.time work.call.invocation⟩
        (Node.after nextState (max node.time work.call.invocation) before.reverse work rest after)

private theorem nextFrom_placement {limits history node before remaining next}
    (shape : node.remaining = before.reverse ++ remaining)
    (h : next ∈ nextFrom limits history node before remaining) :
    ∃ move, Placed limits history node move next := by
  induction remaining generalizing before with
  | nil => simp [nextFrom] at h
  | cons work after ih =>
    have later : node.remaining = (work :: before).reverse ++ after := by
      simpa [List.reverse_cons, List.append_assoc] using shape
    cases atoms : work.atoms with
    | nil => exact ih later (by simpa [nextFrom, atoms] using h)
    | cons atom rest =>
      by_cases hw : inWindow (max node.time work.call.invocation) work.call = true
      · simp only [nextFrom, atoms, hw, ↓reduceIte, List.mem_append, List.mem_map] at h
        rcases h with ⟨state, adm, rfl⟩ | h
        · exact ⟨_, by simpa using Placed.take before.reverse after shape atoms hw adm⟩
        · exact ih later h
      · exact ih later (by simpa [nextFrom, atoms, hw] using h)

theorem successor_placement {limits history node next}
    (h : next ∈ successors limits history node) : ∃ move, Placed limits history node move next :=
  nextFrom_placement (before := []) (by simp) h

private theorem nextFrom_append {limits history node before work atom rest after nextState}
    (atoms : work.atoms = atom :: rest)
    (window : inWindow (max node.time work.call.invocation) work.call = true)
    (admission : nextState ∈ actions limits history node.state work.call atom)
    (scanned : List Work) :
    Node.after nextState (max node.time work.call.invocation)
        (scanned.reverse ++ before) work rest after ∈
      nextFrom limits history node before (scanned ++ work :: after) := by
  induction scanned generalizing before with
  | nil =>
    simp [nextFrom, atoms, window]
    exact Or.inl ⟨nextState, admission, rfl⟩
  | cons first later ih =>
    have tail := ih (before := first :: before)
    have rearranged : (first :: later).reverse ++ before = later.reverse ++ first :: before := by
      simp [List.reverse_cons, List.append_assoc]
    rw [rearranged]
    cases ha : first.atoms with
    | nil => simpa [nextFrom, ha] using tail
    | cons a r =>
      by_cases win : inWindow (max node.time first.call.invocation) first.call = true
      · change _ ∈ nextFrom limits history node before (first :: (later ++ work :: after))
        simp only [nextFrom, ha, win, ↓reduceIte]
        exact List.mem_append_right _ tail
      · simpa [nextFrom, ha, win] using tail

theorem Placed.successor {limits history node move next} (h : Placed limits history node move next) :
    next ∈ successors limits history node := by
  cases h with
  | take before after shape atoms window admission =>
    unfold successors
    rw [shape]
    simpa using nextFrom_append (before := []) atoms window admission before

theorem Placed.clock {limits history node move next} (h : Placed limits history node move next) :
    node.time ≤ move.time ∧ move.time = next.time ∧
      move.call.invocation ≤ move.time ∧
      (move.call.result.unknown = false → move.time ≤ move.call.response) := by
  cases h with
  | take before after shape atoms window admission =>
    simp only [inWindow, Bool.and_eq_true, Nat.ble_eq, Bool.or_eq_true] at window
    exact ⟨Nat.le_max_left _ _, rfl, window.1, fun definite =>
      window.2.elim (fun h => False.elim (Bool.noConfusion (h.symm.trans definite))) id⟩

inductive Trace (limits : Limits) (history : History) : Node → List Placement → Node → Prop
  | nil (node : Node) : Trace limits history node [] node
  | cons {node move mid moves final} : Placed limits history node move mid →
      Trace limits history mid moves final → Trace limits history node (move :: moves) final

theorem Schedule.trace {limits history node} (h : Schedule limits history node) :
    ∃ moves final, Trace limits history node moves final ∧ final.finished = true := by
  induction h with
  | done complete => exact ⟨[], _, .nil _, complete⟩
  | step step _ ih =>
    obtain ⟨move, placement⟩ := successor_placement step
    obtain ⟨moves, final, trace, complete⟩ := ih
    exact ⟨move :: moves, final, .cons placement trace, complete⟩

theorem Trace.schedule {limits history node moves final}
    (h : Trace limits history node moves final) (complete : final.finished = true) :
    Schedule limits history node := by
  induction h with
  | nil => exact .done complete
  | cons placement _ ih => exact .step placement.successor (ih complete)

theorem linearizable_iff_trace {limits history} :
    Linearizable limits history ↔ wellFormed history = true ∧
      ∃ moves final, Trace limits history (initial limits history) moves final ∧ final.finished = true := by
  constructor
  · intro h
    exact ⟨h.1, h.2.trace⟩
  · rintro ⟨h, _, _, trace, finished⟩
    exact ⟨h, trace.schedule finished⟩

theorem Trace.clock {limits history node moves final}
    (trace : Trace limits history node moves final) (inTrace : move ∈ moves) :
    node.time ≤ move.time ∧ move.time ≤ final.time ∧
      move.call.invocation ≤ move.time ∧
      (move.call.result.unknown = false → move.time ≤ move.call.response) := by
  have monotone {n ms f} (t : Trace limits history n ms f) : n.time ≤ f.time := by
    induction t with
    | nil => exact Nat.le_refl _
    | cons placement _ ih => exact Nat.le_trans (placement.clock.2.1 ▸ placement.clock.1) ih
  induction trace with
  | nil => simp at inTrace
  | cons placement tail ih =>
    rcases List.mem_cons.mp inTrace with rfl | inTail
    · have h := placement.clock
      exact ⟨h.1, h.2.1 ▸ monotone tail, h.2.2⟩
    · have h := ih inTail
      exact ⟨Nat.le_trans (placement.clock.2.1 ▸ placement.clock.1) h.1, h.2⟩

theorem Trace.ordered {limits history node moves final} (trace : Trace limits history node moves final) :
    moves.Pairwise (fun left right => left.time ≤ right.time) := by
  induction trace with
  | nil => simp
  | cons placement tail ih =>
    exact List.pairwise_cons.mpr ⟨fun _ member => placement.clock.2.1 ▸ (tail.clock member).1, ih⟩

abbrev Streams := List (StreamId × Call)

def onStream (history : Streams) (stream : StreamId) : History :=
  history.filterMap (fun (id, call) => if id = stream then some call else none)

structure GlobalPosition where
  time : Nat
  stream : StreamId
  ordinal : Nat
  deriving DecidableEq

def GlobalPosition.before (a b : GlobalPosition) : Prop :=
  a.time < b.time ∨ (a.time = b.time ∧
    (a.stream < b.stream ∨ (a.stream = b.stream ∧ a.ordinal < b.ordinal)))

theorem GlobalPosition.trans {a b c : GlobalPosition} (ab : a.before b) (bc : b.before c) : a.before c := by
  rcases ab with beforeTime | ⟨sameTime, ab⟩
  · rcases bc with laterTime | ⟨same, _⟩
    · exact .inl (Nat.lt_trans beforeTime laterTime)
    · exact .inl (same ▸ beforeTime)
  · rcases bc with laterTime | ⟨same, bc⟩
    · exact .inl (sameTime ▸ laterTime)
    · apply Or.inr
      refine ⟨sameTime.trans same, ?_⟩
      rcases ab with beforeStream | ⟨sameStream, beforeOrdinal⟩
      · rcases bc with laterStream | ⟨same, _⟩
        · exact .inl (Nat.lt_trans beforeStream laterStream)
        · exact .inl (same ▸ beforeStream)
      · rcases bc with laterStream | ⟨same, laterOrdinal⟩
        · exact .inl (sameStream ▸ laterStream)
        · exact .inr ⟨sameStream.trans same, Nat.lt_trans beforeOrdinal laterOrdinal⟩

theorem GlobalPosition.trichotomy (a b : GlobalPosition) :
    a.before b ∨ a = b ∨ b.before a := by
  rcases Nat.lt_trichotomy a.time b.time with earlier | eqTime | later
  · exact .inl (.inl earlier)
  · rcases Nat.lt_trichotomy a.stream b.stream with first | eqStream | second
    · exact .inl (.inr ⟨eqTime, .inl first⟩)
    · rcases Nat.lt_trichotomy a.ordinal b.ordinal with first | eqOrdinal | second
      · exact .inl (.inr ⟨eqTime, .inr ⟨eqStream, first⟩⟩)
      · exact .inr (.inl (by cases a; cases b; simp_all))
      · exact .inr (.inr (.inr ⟨eqTime.symm, .inr ⟨eqStream.symm, second⟩⟩))
    · exact .inr (.inr (.inr ⟨eqTime.symm, .inl second⟩))
  · exact .inr (.inr (.inl later))

def Placement.position (move : Placement) (stream : StreamId) (ordinal : Nat) : GlobalPosition :=
  ⟨move.time, stream, ordinal⟩

/-- Each stream has a legal placement. The global lexicographic order extends each
    local placement order as well as real time across streams. -/
def MultiLinearizable (limits : StreamId → Limits) (history : Streams) : Prop :=
  ∃ (moves : StreamId → List Placement) (final : StreamId → Node),
    (∀ stream, let calls := onStream history stream
      wellFormed calls = true ∧ Trace (limits stream) calls (initial (limits stream) calls)
        (moves stream) (final stream) ∧ (final stream).finished = true) ∧
    (∀ stream i j (hi : i < (moves stream).length) (hj : j < (moves stream).length), i < j →
      ((moves stream)[i].position stream i).before ((moves stream)[j].position stream j)) ∧
    ∀ x y i j (hi : i < (moves x).length) (hj : j < (moves y).length),
      let a := (moves x)[i]
      let b := (moves y)[j]
      a.call.result.unknown = false → a.call.response < b.call.invocation →
      (a.position x i).before (b.position y j)

/-- CH7. The local schedules admit a common total order extending real time across streams. -/
theorem CH7 {limits history}
    (localSchedules : ∀ stream, Linearizable (limits stream) (onStream history stream)) :
    MultiLinearizable limits history := by
  classical
  have witnesses : ∀ stream, ∃ moves final,
      Trace (limits stream) (onStream history stream)
        (initial (limits stream) (onStream history stream)) moves final ∧ final.finished = true :=
    fun stream => (localSchedules stream).2.trace
  let moves : StreamId → List Placement := fun stream => (witnesses stream).choose
  let final : StreamId → Node := fun stream => (witnesses stream).choose_spec.choose
  have witness (stream) :
      Trace (limits stream) (onStream history stream)
        (initial (limits stream) (onStream history stream)) (moves stream) (final stream) ∧
        (final stream).finished = true := (witnesses stream).choose_spec.choose_spec
  refine ⟨moves, final, fun stream => ⟨(localSchedules stream).1, (witness stream).1,
    (witness stream).2⟩, ?_, ?_⟩
  · intro stream i j hi hj localOrder
    have order := (witness stream).1.ordered.rel_getElem_of_lt hi hj localOrder
    by_cases time : (moves stream)[i].time = (moves stream)[j].time
    · exact .inr ⟨time, .inr ⟨rfl, localOrder⟩⟩
    · exact .inl (Nat.lt_of_le_of_ne order time)
  · intro x y i j hi hj a b definite realTime
    have inX : a ∈ moves x := List.getElem_mem hi
    have inY : b ∈ moves y := List.getElem_mem hj
    exact .inl (Nat.lt_of_le_of_lt (((witness x).1.clock inX).2.2.2 definite)
      (Nat.lt_of_lt_of_le realTime ((witness y).1.clock inY).2.2.1))

end Logkeeper.Contract
