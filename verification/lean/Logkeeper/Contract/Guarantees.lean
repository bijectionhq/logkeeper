import Logkeeper.Contract.History
import Logkeeper.Contract.Laws

namespace Logkeeper.Contract

theorem State.install_stream (state : State) (next : Stream) (call : Call) :
    (state.install next call).stream = next := by
  cases h : call.sealEpoch <;> cases hn : next.sealed <;> simp [State.install, h, hn]

theorem ordinary_progress {limits history state call atom next}
    (used : ordinary limits history state call atom = some next) :
    Progress state.stream next.stream := by
  cases atom with
  | put epoch position bytes =>
    simp only [ordinary, Option.map_eq_some_iff] at used
    obtain ⟨⟨value, out⟩, success, eq⟩ := used
    subst next
    exact (put_facts success).progress
  | acknowledge =>
    have eq := (guarded_eq_some.mp used).2
    subst next
    exact .refl _
  | whole =>
    cases ho : call.op with
    | obs obs =>
      simp only [ordinary, ho, guarded_eq_some] at used
      obtain ⟨_, rfl⟩ := used
      exact .refl _
    | «mut» mutation =>
      simp only [ordinary, ho] at used
      cases hr : call.result with
      | ok v =>
        rw [hr] at used
        cases hd : (Spec.decide limits state.stream call.session mutation).success with
        | none => simp [hd] at used
        | some data =>
          obtain ⟨value, out⟩ := data
          simp only [hd, guarded_eq_some] at used
          rw [← used.2, State.install_stream]
          exact success_progress hd
      | err reason =>
        rw [hr] at used
        by_cases hu : (Response.err reason).unknown = true
        · simp only [hu, ↓reduceIte, Option.map_eq_some_iff] at used
          obtain ⟨⟨value, out⟩, success, eq⟩ := used
          rw [← eq, State.install_stream]
          exact success_progress success
        · have rejected : guarded
              ((Spec.decide limits state.stream call.session mutation).refusals.any
                (Refusal.matches state.stream.head reason) &&
                mutation.epoch.all (fenceHint history call)) state = some next := by
            simpa only [hu, Bool.false_eq_true, ↓reduceIte] using used
          rw [← (guarded_eq_some.mp rejected).2]
          exact .refl _

private theorem override_log (state : State) (epoch : Epoch) (holder : Holder) :
    (state.overrideHolder epoch holder).log = state.stream.log := by
  cases hs : state.stream <;> simp [State.overrideHolder, hs, Stream.log]

private theorem override_floor (state : State) (epoch : Epoch) (holder : Holder) :
    (state.overrideHolder epoch holder).floor = state.stream.floor := by
  cases hs : state.stream <;> simp [State.overrideHolder, hs, Stream.floor]

private theorem override_end (state : State) (epoch : Epoch) (holder : Holder) :
    (state.overrideHolder epoch holder).ended = state.stream.ended := by
  cases hs : state.stream <;> simp [State.overrideHolder, hs, Stream.ended]

private theorem restore_log (state : State) (next : Stream) :
    (state.restoreHolder next).log = next.log := by cases next <;> rfl

private theorem restore_floor (state : State) (next : Stream) :
    (state.restoreHolder next).floor = next.floor := by cases next <;> rfl

private theorem restore_end (state : State) (next : Stream) :
    (state.restoreHolder next).ended = next.ended := by cases next <;> rfl

private theorem restored_progress {state : State} {epoch holder next}
    (h : Progress (state.overrideHolder epoch holder) next) :
    Progress state.stream (state.restoreHolder next) := by
  refine ⟨?_, ?_, ?_, ?_, ?_⟩
  · simpa only [override_log, restore_log] using h.logPrefix
  · simpa only [override_floor, restore_floor] using h.floor
  · simpa only [override_floor, restore_floor, Stream.head, override_log, restore_log] using h.floorBound
  · cases hn : next with
    | live l => exact .refl _
    | absent =>
      cases hs : state.stream with
      | absent => exact .refl _
      | live l =>
        obtain ⟨_, _, contradiction, _⟩ := h.sealOrder epoch holder (by simp [State.overrideHolder, hs, Stream.sealed])
        simp [hn, Stream.sealed] at contradiction
  · simpa only [override_end, restore_end, override_log, restore_log] using h.terminal

theorem adopted_progress {limits state call atom next}
    (used : adopted limits state call atom = some next) :
    Progress state.stream next.stream := by
  cases he : call.adoptionEpoch with
  | none => simp [adopted, he] at used
  | some epoch =>
    by_cases possible : state.canAdopt call epoch = true
    · simp only [adopted, he, possible, ↓reduceIte, Option.map_eq_some_iff] at used
      obtain ⟨⟨value, out⟩, admitted, rfl⟩ := used
      apply restored_progress (epoch := epoch) (holder := call.session.holder)
      cases atom with
      | put e position bytes => exact (put_facts admitted).progress
      | acknowledge => simp [adoptionDecision] at admitted
      | whole =>
        cases ho : call.op with
        | obs obs => simp [adoptionDecision, ho] at admitted
        | «mut» mutation =>
          exact success_progress (by simpa only [adoptionDecision, ho] using admitted)
    · simp [adopted, he, possible] at used

theorem action_cases {limits history state call atom next}
    (used : next ∈ actions limits history state call atom) :
    ordinary limits history state call atom = some next ∨ adopted limits state call atom = some next := by
  unfold actions at used
  simp only [List.mem_append, Option.mem_toList] at used
  rcases used with normal | adopted
  · apply Or.inl
    cases pending : state.adoptingBefore with
    | none => simpa [pending] using normal
    | some lower =>
      by_cases higher : call.sealEpoch.any (fun e => Nat.blt lower e) = true
      · simp [pending, higher, Option.filter_eq_some_iff] at normal
        exact normal.1
      · simp [pending, higher] at normal
  · exact Or.inr adopted

theorem Placed.action {limits history before move after}
    (used : Placed limits history before move after) :
    after.state ∈ actions limits history before.state move.call move.atom := by
  cases used with
  | take _ _ _ _ _ admission => exact admission

theorem Placed.progress {limits history before move after}
    (used : Placed limits history before move after) :
    Progress before.state.stream after.state.stream :=
  (action_cases used.action).elim ordinary_progress adopted_progress

theorem Trace.progress {limits history before moves after}
    (trace : Trace limits history before moves after) : Progress before.state.stream after.state.stream := by
  induction trace with
  | nil => exact .refl _
  | cons first _ ih => exact first.progress.trans ih

private def lowerScan (call : Call) (lower : Lsn) (history : History) : Lsn :=
  history.foldl (fun lower other =>
    if other.response < call.invocation then max lower (other.acknowledges.getD 0) else lower) lower

private theorem lowerScan_monotone (call : Call) (lower : Lsn) (history : History) :
    lower ≤ lowerScan call lower history := by
  induction history generalizing lower with
  | nil => exact Nat.le_refl _
  | cons other history ih =>
    unfold lowerScan at *
    rw [List.foldl_cons]
    split
    · exact Nat.le_trans (Nat.le_max_left _ _) (ih _)
    · exact ih lower

theorem ackLower_includes {history call earlier last}
    (inHistory : earlier ∈ history)
    (ack : earlier.acknowledges = some last) (realTime : earlier.response < call.invocation) :
    last ≤ ackLower history call := by
  have bounded (lower : Lsn) : last ≤ lowerScan call lower history := by
    induction history generalizing lower with
    | nil => simp at inHistory
    | cons first tail ih =>
      rw [List.mem_cons] at inHistory
      change last ≤ lowerScan call
        (if first.response < call.invocation then max lower (first.acknowledges.getD 0) else lower) tail
      rcases inHistory with rfl | inTail
      · rw [ite_eq_left realTime, ack]
        exact Nat.le_trans (Nat.le_max_right _ _) (lowerScan_monotone _ _ _)
      · exact ih inTail _
  exact bounded 0

theorem placed_observation {limits history before move after obs}
    (step : Placed limits history before move after) (op : move.call.op = .obs obs)
    (atom : move.atom = .whole) :
    after.state = before.state ∧
      Spec.permits before.state.stream before.state.installed move.call.session obs move.call.result = true ∧
      (∀ mode v, obs = .head mode → move.call.result = .ok (.view v) →
        ackLower history move.call ≤ v.head) := by
  have ordinaryStep : ordinary limits history before.state move.call move.atom = some after.state := by
    rcases action_cases step.action with ordinary | adoption
    · exact ordinary
    · simp [adopted, Call.adoptionEpoch, op] at adoption
  simp only [atom, ordinary, op, guarded_eq_some, Bool.and_eq_true] at ordinaryStep
  refine ⟨ordinaryStep.2.symm, ordinaryStep.1.2, ?_⟩
  intro mode v obsEq res
  subst obs
  simpa [observationAck, res] using ordinaryStep.1.1

/-- CG7. Both head modes cover every append acknowledged before invocation. -/
theorem acknowledged_covers_acks {limits history before move after mode v earlier last}
    (step : Placed limits history before move after)
    (op : move.call.op = .obs (.head mode)) (atom : move.atom = .whole)
    (result : move.call.result = .ok (.view v)) (inHistory : earlier ∈ history)
    (ack : earlier.acknowledges = some last) (realTime : earlier.response < move.call.invocation) :
    last ≤ v.head :=
  Nat.le_trans (ackLower_includes inHistory ack realTime)
    ((placed_observation step op atom).2.2 mode v rfl result)

/-- CG8. A trimmed read requests a position strictly below a committed floor. -/
theorem trimmed_only_below_observed_floor {limits history before move after start max floor}
    (step : Placed limits history before move after)
    (op : move.call.op = .obs (.read start max)) (atom : move.atom = .whole)
    (result : move.call.result = .err (.trimmed floor)) :
    start < floor ∧ floor ≤ before.state.stream.floor :=
  trimmed_sound (result ▸ (placed_observation step op atom).2.1)

theorem seal_placement {limits history before move after epoch guard head}
    (step : Placed limits history before move after)
    (opcode : move.call.op = .mut (.seal epoch guard)) (atom : move.atom = .whole)
    (result : move.call.result = .ok (.position head)) :
    head = before.state.stream.head ∧ after.state.stream.sealed = some (epoch, move.call.session.holder) ∧
      after.state.returnedEpoch = some (max (before.state.returnedEpoch.getD 0) epoch) ∧
      ackLower history move.call ≤ head := by
  have ordinaryStep : ordinary limits history before.state move.call move.atom = some after.state := by
    rcases action_cases step.action with ordinary | adoption
    · exact ordinary
    · simp [adopted, Call.adoptionEpoch, opcode] at adoption
  simp only [atom, ordinary, opcode, result] at ordinaryStep
  cases hd : (Spec.decide limits before.state.stream move.call.session (.seal epoch guard)).success with
  | none => simp [hd] at ordinaryStep
  | some pair =>
    obtain ⟨value, out⟩ := pair
    simp only [hd, guarded_eq_some, Bool.and_eq_true, mutationAck, Nat.ble_eq] at ordinaryStep
    have reported := of_decide_eq_true ordinaryStep.1.1
    have covers := ordinaryStep.1.2
    have updated := ordinaryStep.2
    cases hs : before.state.stream with
    | absent => simp [hs, Spec.decide] at hd
    | live l =>
      obtain ⟨hv, ho, _, _⟩ := seal_success (hs ▸ hd)
      subst out
      refine ⟨Value.position.inj (reported.trans hv), ?_, ?_, covers⟩
      · rw [← updated, State.install_stream]
        rfl
      · rw [← updated]
        simp [State.install, Call.sealEpoch, opcode, result, Response.unknown, Stream.sealed]

/-- CG2. A returned seal covers every earlier acknowledged append. -/
theorem seal_covers_prior_acks {limits history before move after epoch guard head earlier last}
    (step : Placed limits history before move after)
    (op : move.call.op = .mut (.seal epoch guard)) (atom : move.atom = .whole)
    (result : move.call.result = .ok (.position head)) (inHistory : earlier ∈ history)
    (ack : earlier.acknowledges = some last) (realTime : earlier.response < move.call.invocation) :
    last ≤ head :=
  Nat.le_trans (ackLower_includes inHistory ack realTime) (seal_placement step op atom result).2.2.2

def Node.atomsAt (node : Node) (index : Nat) : List Atom :=
  (node.remaining[index]?.map Work.atoms).getD []

def Node.callAt (node : Node) (index : Nat) : Option Call :=
  node.remaining[index]?.map Work.call

def traceAtoms (moves : List Placement) (index : Nat) : List Atom :=
  moves.filterMap (fun move => if move.index = index then some move.atom else none)

theorem Placed.consumes {limits history before move after}
    (used : Placed limits history before move after) (index : Nat) :
    before.atomsAt index =
      (if move.index = index then [move.atom] else []) ++ after.atomsAt index := by
  cases used with
  | take earlier later shape atoms _ _ =>
    simp only [Node.atomsAt, shape, Node.after, List.reverse_reverse]
    rename_i node newState work atom rest
    by_cases left : index < earlier.length
    · have ne : earlier.length ≠ index := Nat.ne_of_gt left
      simp only [ne, ↓reduceIte, List.nil_append, List.getElem?_append_left left]
    · have right : earlier.length ≤ index := Nat.le_of_not_gt left
      simp only [List.getElem?_append_right right]
      by_cases this : earlier.length = index
      · simp [← this, atoms]
      · have positive : 0 < index - earlier.length := Nat.sub_pos_of_lt
          (Nat.lt_of_le_of_ne right this)
        obtain ⟨pred, hp⟩ := Nat.exists_eq_succ_of_ne_zero (Nat.ne_of_gt positive)
        simp [this, hp]

theorem Placed.calls {limits history before move after}
    (used : Placed limits history before move after) :
    before.remaining.map Work.call = after.remaining.map Work.call := by
  cases used with
  | take earlier later shape _ _ _ =>
    simp [shape, Node.after]

theorem Placed.source {limits history before move after}
    (used : Placed limits history before move after) :
    before.callAt move.index = some move.call := by
  cases used with
  | take earlier later shape _ _ _ =>
    simp [Node.callAt, shape]

theorem Trace.consumes {limits history before moves after}
    (trace : Trace limits history before moves after) (index : Nat) :
    before.atomsAt index = traceAtoms moves index ++ after.atomsAt index := by
  induction trace with
  | nil => rfl
  | cons used tail ih =>
    rw [used.consumes, ih]
    rename_i move _ remaining _
    by_cases same : move.index = index <;> simp [traceAtoms, same]

theorem Trace.calls {limits history before moves after}
    (trace : Trace limits history before moves after) :
    before.remaining.map Work.call = after.remaining.map Work.call := by
  induction trace with
  | nil => rfl
  | cons used tail ih => exact used.calls.trans ih

theorem Trace.source {limits history before moves after move}
    (trace : Trace limits history before moves after) (member : move ∈ moves) :
    before.callAt move.index = some move.call := by
  induction trace with
  | nil => simp at member
  | cons used tail ih =>
    rcases List.mem_cons.mp member with rfl | inTail
    · exact used.source
    · simp only [Node.callAt, ← List.getElem?_map] at *
      rw [used.calls]
      exact ih inTail

theorem Trace.atom {limits history before moves after move}
    (trace : Trace limits history before moves after) (member : move ∈ moves) :
    move.atom ∈ before.atomsAt move.index := by
  rw [trace.consumes]
  apply List.mem_append_left
  apply List.mem_filterMap.mpr
  exact ⟨move, member, by simp⟩

theorem initial_calls (limits : Limits) (history : History) :
    (initial limits history).remaining.map Work.call = history := by
  simp [initial, split, List.map_map, Function.comp_def]

theorem initial_source {limits history move members final}
    (trace : Trace limits history (initial limits history) members final) (member : move ∈ members) :
    history[move.index]? = some move.call := by
  have source := trace.source member
  simp only [Node.callAt, ← List.getElem?_map, initial_calls] at source
  exact source

theorem initial_atoms {limits history index call} (source : history[index]? = some call) :
    (initial limits history).atomsAt index = splitCall limits call := by
  simp [Node.atomsAt, initial, split, List.getElem?_zipIdx, source]

theorem completed_queue {node : Node} {index : Nat} {call : Call} (finished : node.finished = true)
    (source : node.callAt index = some call) (required : call.mustPlace = true) :
    node.atomsAt index = [] := by
  cases h : node.remaining[index]? with
  | none => simp [Node.callAt, h] at source
  | some work =>
    have callEq : work.call = call := by simpa [Node.callAt, h] using source
    have well := (Bool.and_eq_true_iff.mp finished).2
    have queue := List.all_eq_true.mp well work (List.mem_of_getElem? h)
    simpa [Node.atomsAt, h, callEq, required] using queue

theorem required_atoms {limits history moves final index call}
    (trace : Trace limits history (initial limits history) moves final)
    (finished : final.finished = true) (source : history[index]? = some call)
    (required : call.mustPlace = true) :
    traceAtoms moves index = splitCall limits call := by
  have present : final.callAt index = some call := by
    simp only [Node.callAt, ← List.getElem?_map, ← trace.calls, initial_calls]
    exact source
  have consumed := trace.consumes index
  rw [initial_atoms source, completed_queue finished present required, List.append_nil] at consumed
  exact consumed.symm

theorem required_atom_placed {limits history moves final index call atom}
    (trace : Trace limits history (initial limits history) moves final)
    (finished : final.finished = true) (source : history[index]? = some call)
    (required : call.mustPlace = true) (requested : atom ∈ splitCall limits call) :
    ∃ move ∈ moves, move.index = index ∧ move.call = call ∧ move.atom = atom := by
  rw [← required_atoms trace finished source required] at requested
  obtain ⟨move, member, consumed⟩ := List.mem_filterMap.mp requested
  by_cases idx : move.index = index
  · have eq : move.atom = atom := by simpa [idx] using consumed
    have hc := initial_source trace member
    rw [idx, source] at hc
    exact ⟨move, member, idx, (Option.some.inj hc).symm, eq⟩
  · simp [idx] at consumed

/-- CG5. The placed records of an unknown batch are a prefix of exactly its submitted atoms. -/
theorem unavailable_is_a_prefix {limits history moves final index call epoch position records}
    (trace : Trace limits history (initial limits history) moves final)
    (source : history[index]? = some call)
    (op : call.op = .mut (.append epoch position records)) (unknown : call.result.unknown = true) :
    traceAtoms moves index <+:
      (records.zipIdx position).map (fun (bytes, pos) => Atom.put epoch pos bytes) := by
  have consumed := trace.consumes index
  rw [initial_atoms source] at consumed
  by_cases args : Spec.argOk limits position records = true
  · simp only [splitCall, op, unknown, args, ↓reduceIte] at consumed
    exact ⟨_, consumed.symm⟩
  · simp [splitCall, op, unknown, args] at consumed
    exact ⟨(records.zipIdx position).map (fun (bytes, pos) => Atom.put epoch pos bytes), by simp [consumed]⟩

theorem definitely_refused_atom {limits history moves final move mutOp reason}
    (trace : Trace limits history (initial limits history) moves final)
    (member : move ∈ moves) (op : move.call.op = .mut mutOp)
    (result : move.call.result = .err reason) (definite : (Response.err reason).unknown = false) :
    move.atom = .whole := by
  have queue := trace.atom member
  rw [initial_atoms (initial_source trace member)] at queue
  cases mutOp <;> simpa [splitCall, op, result, definite, Call.acknowledges] using queue

theorem refused_stutters {limits history before move after mutOp reason}
    (step : Placed limits history before move after)
    (atom : move.atom = .whole) (op : move.call.op = .mut mutOp)
    (result : move.call.result = .err reason) (definite : (Response.err reason).unknown = false) :
    after.state = before.state := by
  rcases action_cases step.action with normal | adoption
  · simp only [ordinary, atom, op, result, definite, Bool.false_eq_true, ↓reduceIte, guarded_eq_some] at normal
    exact normal.2.symm
  · cases e : move.call.adoptionEpoch <;>
      simp [adopted, e, State.canAdopt, result, definite] at adoption

/-- CG4. A definitely refused mutation is a single inert step. This forbids records
    attributed to the refusal even when another call wrote the same bytes. -/
theorem fenced_never_commits {limits history moves final before move after mutOp reason}
    (trace : Trace limits history (initial limits history) moves final)
    (member : move ∈ moves) (step : Placed limits history before move after)
    (op : move.call.op = .mut mutOp) (result : move.call.result = .err reason)
    (definite : (Response.err reason).unknown = false) :
    after.state.stream.log = before.state.stream.log :=
  congrArg (fun s : State => s.stream.log)
    (refused_stutters step (definitely_refused_atom trace member op result definite) op result definite)

theorem Trace.concat {limits history first left mid right final}
    (l : Trace limits history first left mid) (r : Trace limits history mid right final) :
    Trace limits history first (left ++ right) final := by
  induction l with
  | nil => exact r
  | cons step _ ih => exact .cons step (ih r)

theorem Trace.decompose {limits history start moves final move}
    (trace : Trace limits history start moves final) (member : move ∈ moves) :
    ∃ prefixMoves rest before after,
      moves = prefixMoves ++ move :: rest ∧
      Trace limits history start prefixMoves before ∧ Placed limits history before move after ∧
      Trace limits history after rest final := by
  induction trace with
  | nil => simp at member
  | cons step tail ih =>
    rcases List.mem_cons.mp member with rfl | inTail
    · exact ⟨[], _, _, _, rfl, .nil _, step, tail⟩
    · obtain ⟨pres, rest, before, after, ordered, prefixTrace, placed, suffixTrace⟩ := ih inTail
      exact ⟨_ :: pres, rest, before, after, congrArg (List.cons _) ordered,
        .cons step prefixTrace, placed, suffixTrace⟩

theorem Trace.between {limits history start moves final left right}
    (trace : Trace limits history start moves final)
    (earlier : left ∈ moves) (later : right ∈ moves) (ordered : left.time < right.time) :
    ∃ beforeLeft afterLeft between beforeRight afterRight,
      Placed limits history beforeLeft left afterLeft ∧
      Trace limits history afterLeft between beforeRight ∧
      Placed limits history beforeRight right afterRight := by
  obtain ⟨pres, tail, before, after, shape, fst, placed, snd⟩ := trace.decompose earlier
  have inTail : right ∈ tail := by
    rw [shape, List.mem_append, List.mem_cons] at later
    rcases later with inHead | same | inTail
    · have bounded := (fst.clock inHead).2.1
      exact False.elim (Nat.not_lt_of_ge (Nat.le_trans bounded placed.clock.1) ordered)
    · exact False.elim (Nat.lt_irrefl _ (same ▸ ordered))
    · exact inTail
  obtain ⟨between, _, beforeRight, afterRight, _, mid, p, _⟩ := snd.decompose inTail
  exact ⟨before, after, between, beforeRight, afterRight, placed, mid, p⟩

theorem in_real_time {limits history before moves final left right}
    (trace : Trace limits history before moves final) (first : left ∈ moves) (second : right ∈ moves)
    (definite : left.call.result.unknown = false) (order : left.call.response < right.call.invocation) :
    left.time < right.time :=
  Nat.lt_of_le_of_lt ((trace.clock first).2.2.2 definite)
    (Nat.lt_of_lt_of_le order (trace.clock second).2.2.1)

theorem SealLE.epochLE {a b} (h : SealLE a b) :
    Spec.epochLE (a.map Prod.fst) (b.map Prod.fst) = true := by
  cases a with
  | none => rfl
  | some ballot =>
    obtain ⟨epoch, holder⟩ := ballot
    obtain ⟨epoch', holder', out, relation⟩ := h epoch holder rfl
    have le : epoch ≤ epoch' := relation.elim Nat.le_of_lt (fun eq => Nat.le_of_eq eq.1)
    simpa [Spec.epochLE, out] using le

theorem linearizable_projection {limits history before move after v}
    (step : Placed limits history before move after)
    (op : move.call.op = .obs (.head .linearizable)) (atom : move.atom = .whole)
    (result : move.call.result = .ok (.view v)) :
    v.head = before.state.stream.head ∧ v.floor = before.state.stream.floor ∧
      v.epoch = before.state.stream.sealed.map Prod.fst := by
  obtain ⟨live, hs, hv⟩ := linearizable_view_projection (result ▸ (placed_observation step op atom).2.1)
  have head := congrArg View.head hv
  have floor := congrArg View.floor hv
  have epoch := congrArg View.epoch hv
  exact ⟨by simpa [hs, Spec.view, Stream.head, Stream.log, Live.head] using head,
    by simpa [hs, Spec.view, Stream.floor] using floor,
    by simpa [hs, Spec.view, Stream.sealed] using epoch⟩

/-- CG6. Linearizable observations ordered in real time have nondecreasing head, floor,
    and epoch. The bounds apply to views from different sessions. -/
theorem linearizable_views_monotone {limits history start moves final left right a b}
    (trace : Trace limits history start moves final)
    (first : left ∈ moves) (second : right ∈ moves)
    (leftOp : left.call.op = .obs (.head .linearizable)) (rightOp : right.call.op = .obs (.head .linearizable))
    (leftAtom : left.atom = .whole) (rightAtom : right.atom = .whole)
    (leftResult : left.call.result = .ok (.view a)) (rightResult : right.call.result = .ok (.view b))
    (order : left.call.response < right.call.invocation) :
    a.head ≤ b.head ∧ a.floor ≤ b.floor ∧ Spec.epochLE a.epoch b.epoch = true := by
  have realTime := in_real_time trace first second (by simp [leftResult, Response.unknown]) order
  obtain ⟨_, _, _, _, _, l, between, r⟩ := trace.between first second realTime
  obtain ⟨lh, lf, le⟩ := linearizable_projection l leftOp leftAtom leftResult
  obtain ⟨rh, rf, re⟩ := linearizable_projection r rightOp rightAtom rightResult
  have same := (placed_observation l leftOp leftAtom).1
  have progress := between.progress
  rw [same] at progress
  exact ⟨lh ▸ rh ▸ progress.head, lf ▸ rf ▸ progress.floor, le ▸ re ▸ progress.sealOrder.epochLE⟩

theorem adopted_requires_unknown {limits state call atom next}
    (placed : adopted limits state call atom = some next) : call.result.unknown = true := by
  cases epoch : call.adoptionEpoch with
  | none => simp [adopted, epoch] at placed
  | some e =>
    by_cases h : call.result.unknown = true
    · exact h
    · simp [adopted, epoch, State.canAdopt, h] at placed

theorem placed_mutation_ok {limits history before move after op value}
    (step : Placed limits history before move after) (atom : move.atom = .whole)
    (opcode : move.call.op = .mut op) (result : move.call.result = .ok value) :
    Success limits before.state.stream move.call.session op value after.state.stream := by
  rcases action_cases step.action with normal | adoption
  · simp only [atom, ordinary, opcode, result] at normal
    cases decision : (Spec.decide limits before.state.stream move.call.session op).success with
    | none => simp [decision] at normal
    | some pair =>
      obtain ⟨v, next⟩ := pair
      simp only [decision, guarded_eq_some, Bool.and_eq_true, decide_eq_true_eq] at normal
      rw [← normal.2, State.install_stream, normal.1.1]
      exact decision
  · have := adopted_requires_unknown adoption
    simp [result, Response.unknown] at this

/-- CG9. Once the end returns, all later effects retain the same terminal bytes and
    the same terminal size. A later successful create would require an open stream. -/
theorem ended_is_forever {limits history beforeEnd endMove afterEnd moves beforeLater later afterLater epoch size}
    (ending : Placed limits history beforeEnd endMove afterEnd)
    (endAtom : endMove.atom = .whole)
    (endOp : endMove.call.op = .mut (.endStream epoch size))
    (success : endMove.call.result = .ok .unit)
    (between : Trace limits history afterEnd moves beforeLater)
    (placed : Placed limits history beforeLater later afterLater) :
    afterLater.state.stream.ended = some size ∧ afterLater.state.stream.log = afterEnd.state.stream.log ∧
      (∀ id value, later.atom = .whole → later.call.op = .mut (.create id) →
        later.call.result ≠ .ok value) := by
  have ended := (end_at_head (placed_mutation_ok ending endAtom endOp success)).2
  have still := between.progress.terminal size ended
  have final := placed.progress.terminal size still.1
  refine ⟨final.1, final.2.trans still.2, ?_⟩
  intro id v atom op result
  have openStream := (create_success (placed_mutation_ok placed atom op result)).2.2.2
  rw [still.1] at openStream
  contradiction

theorem State.install_returned (state : State) (out : Stream) (call : Call) :
    state.returnedEpoch.getD 0 ≤ (state.install out call).returnedEpoch.getD 0 := by
  cases h : call.sealEpoch <;> cases hs : out.sealed <;>
    simp [State.install, h, hs]
  split <;> simp [Nat.le_max_left]

theorem ordinary_returned {limits history state call atom next}
    (used : ordinary limits history state call atom = some next) :
    state.returnedEpoch.getD 0 ≤ next.returnedEpoch.getD 0 := by
  cases atom with
  | put epoch position bytes =>
    simp only [ordinary, Option.map_eq_some_iff] at used
    obtain ⟨⟨value, out⟩, _, rfl⟩ := used
    exact Nat.le_refl _
  | acknowledge =>
    rw [← (guarded_eq_some.mp used).2]
    exact Nat.le_refl _
  | whole =>
    cases ho : call.op with
    | obs obs =>
      simp only [ordinary, ho, guarded_eq_some] at used
      rw [← used.2]
      exact Nat.le_refl _
    | «mut» mutation =>
      simp only [ordinary, ho] at used
      cases hr : call.result with
      | ok v =>
        rw [hr] at used
        cases hd : (Spec.decide limits state.stream call.session mutation).success with
        | none => simp [hd] at used
        | some data =>
          obtain ⟨value, out⟩ := data
          simp only [hd, guarded_eq_some] at used
          rw [← used.2]
          exact state.install_returned out call
      | err reason =>
        rw [hr] at used
        by_cases hu : (Response.err reason).unknown = true
        · simp only [hu, ↓reduceIte, Option.map_eq_some_iff] at used
          obtain ⟨⟨value, out⟩, _, eq⟩ := used
          rw [← eq]
          exact state.install_returned out call
        · have rejected : guarded
              ((Spec.decide limits state.stream call.session mutation).refusals.any
                (Refusal.matches state.stream.head reason) &&
                mutation.epoch.all (fenceHint history call)) state = some next := by
            simpa only [hu, Bool.false_eq_true, ↓reduceIte] using used
          rw [← (guarded_eq_some.mp rejected).2]
          exact Nat.le_refl _

theorem adopted_returned {limits state call atom next}
    (used : adopted limits state call atom = some next) :
    next.returnedEpoch = state.returnedEpoch ∧
      ∃ epoch, call.adoptionEpoch = some epoch ∧ state.returnedEpoch.getD 0 ≤ epoch := by
  cases he : call.adoptionEpoch with
  | none => simp [adopted, he] at used
  | some epoch =>
    by_cases possible : state.canAdopt call epoch = true
    · simp only [adopted, he, possible, ↓reduceIte, Option.map_eq_some_iff] at used
      obtain ⟨⟨_, _⟩, _, rfl⟩ := used
      simp only [State.canAdopt, Bool.and_eq_true] at possible
      refine ⟨rfl, epoch, rfl, ?_⟩
      cases h : state.returnedEpoch with
      | none => simp
      | some returned => simpa [h] using possible.2
    · simp [adopted, he, possible] at used

theorem Trace.returned_monotone {limits history before moves after}
    (trace : Trace limits history before moves after) :
    before.state.returnedEpoch.getD 0 ≤ after.state.returnedEpoch.getD 0 := by
  induction trace with
  | nil => exact Nat.le_refl _
  | cons step _ ih =>
    apply Nat.le_trans _ ih
    rcases action_cases step.action with normal | adoption
    · exact ordinary_returned normal
    · rw [(adopted_returned adoption).1]
      exact Nat.le_refl _

inductive WriterMutation : Op → Atom → Epoch → Prop
  | put (epoch start position bytes) : WriterMutation (.mut (.append epoch start bytesInBatch))
      (.put epoch position bytes) epoch
  | trim (epoch through) : WriterMutation (.mut (.trim epoch through)) .whole epoch
  | endStream (epoch size) : WriterMutation (.mut (.endStream epoch size)) .whole epoch

theorem writer_placement_holds {limits history before move after epoch value}
    (step : Placed limits history before move after)
    (mutation : WriterMutation move.call.op move.atom epoch)
    (result : move.call.result = .ok value) :
    before.state.stream.sealed = some (epoch, move.call.session.holder) := by
  cases shape : move.call.op <;> cases atom : move.atom <;> rw [shape, atom] at mutation <;>
    cases mutation
  case «mut».put.put =>
    rcases action_cases step.action with ordinary | adoption
    · rw [atom] at ordinary
      simp only [Contract.ordinary, Option.map_eq_some_iff] at ordinary
      obtain ⟨⟨_, _⟩, admitted, _⟩ := ordinary
      exact (holds_iff.mp (put_facts admitted).holds).1
    · have h := adopted_requires_unknown adoption
      simp [result, Response.unknown] at h
  case «mut».whole.trim =>
    exact (holds_iff.mp (mutation_requires_seal (placed_mutation_ok step atom shape result)
      (.inr (.inl ⟨_, rfl⟩)))).1
  case «mut».whole.endStream =>
    exact (holds_iff.mp (mutation_requires_seal (placed_mutation_ok step atom shape result)
      (.inr (.inr ⟨_, rfl⟩)))).1

/-- CG3. A later successful writer effect cannot use an older epoch or a competing
    session at the same epoch. An adopted effect cannot come from below a returned seal. -/
theorem nothing_after_returned_seal
    {limits history beforeSeal sealMove afterSeal middle beforeLater later afterLater epoch guard head}
    (sealing : Placed limits history beforeSeal sealMove afterSeal)
    (sealAtom : sealMove.atom = .whole) (sealOp : sealMove.call.op = .mut (.seal epoch guard))
    (okSeal : sealMove.call.result = .ok (.position head))
    (between : Trace limits history afterSeal middle beforeLater)
    (placement : Placed limits history beforeLater later afterLater) :
    (∀ e value, WriterMutation later.call.op later.atom e → later.call.result = .ok value →
      epoch < e ∨ (epoch = e ∧ sealMove.call.session.holder = later.call.session.holder)) ∧
    (adopted limits beforeLater.state later.call later.atom = some afterLater.state →
      ∃ e, later.call.adoptionEpoch = some e ∧ epoch ≤ e) := by
  obtain ⟨_, sealed, returned, _⟩ := seal_placement sealing sealOp sealAtom okSeal
  refine ⟨?_, ?_⟩
  · intro e value mutation result
    have laterSeal := writer_placement_holds placement mutation result
    obtain ⟨e', holder, equal, order⟩ := between.progress.sealOrder _ _ sealed
    rw [laterSeal] at equal
    have pair := Option.some.inj equal
    have epochs : e = e' := congrArg Prod.fst pair
    have holders : later.call.session.holder = holder := congrArg Prod.snd pair
    simpa only [← epochs, ← holders] using order
  · intro adoption
    obtain ⟨_, e, h, lower⟩ := adopted_returned adoption
    have bound := between.returned_monotone
    rw [returned] at bound
    exact ⟨e, h, Nat.le_trans (Nat.le_max_right _ _) (Nat.le_trans bound lower)⟩

theorem ack_placement {limits history before move after epoch position records last}
    (placed : Placed limits history before move after)
    (atom : move.atom = .acknowledge)
    (op : move.call.op = .mut (.append epoch position records))
    (result : move.call.result = .ok (.position last)) :
    after.state = before.state ∧ last = position + records.length - 1 ∧
      ∀ i (index : i < records.length),
        after.state.stream.log[position - 1 + i]? = some (epoch, records[i]) := by
  rcases action_cases placed.action with normal | adoption
  · simp only [atom, ordinary, guarded_eq_some, ackResult, op, result, Bool.and_eq_true,
      beq_iff_eq, acknowledgedRecords, decide_eq_true_eq] at normal
    refine ⟨normal.2.symm, normal.1.1.2, ?_⟩
    intro i index
    have exactRecords := congrArg (fun rs : List Record => rs[i]?) normal.1.2
    rw [← normal.2]
    simpa [List.getElem?_take, List.getElem?_drop, List.getElem?_map, index] using exactRecords
  · have := adopted_requires_unknown adoption
    simp [result, Response.unknown] at this

theorem pageRecord_committed {log head start count position bytes}
    (member : (position, bytes) ∈ Spec.pageRecords log head start count) :
    ∃ epoch, log[position - 1]? = some (epoch, bytes) := by
  have positive : 0 < start := by
    by_cases zero : start = 0
    · simp [Spec.pageRecords, zero] at member
    · exact Nat.pos_of_ne_zero zero
  have nonzero := Nat.ne_of_gt positive
  simp only [Spec.pageRecords, nonzero, ↓reduceIte, List.mem_map] at member
  obtain ⟨⟨record, index⟩, inPage, eq⟩ := member
  obtain ⟨slot, atSlot⟩ := List.mem_iff_getElem?.mp inPage
  rw [List.getElem?_zipIdx] at atSlot
  cases h : (((log.take head).drop (start - 1)).take count)[slot]? with
  | none => simp [h] at atSlot
  | some seen =>
    simp [h] at atSlot
    have fromPosition : position = start + slot := by
      have indexEq : index = position := congrArg Prod.fst eq
      exact indexEq.symm.trans atSlot.2.symm
    have recordsEq : record.2 = bytes := congrArg Prod.snd eq
    have beforeCount : slot < count := by
      have inTake := (List.getElem?_eq_some_iff.mp h).choose
      exact Nat.lt_of_lt_of_le inTake (List.length_take_le _ _)
    have h' : (log.take head)[start - 1 + slot]? = some seen := by
      simpa [List.getElem?_take, List.getElem?_drop, beforeCount] using h
    have beforeHead : start - 1 + slot < head := by
      have inTake := (List.getElem?_eq_some_iff.mp h').choose
      exact Nat.lt_of_lt_of_le inTake (List.length_take_le _ _)
    have get : log[start - 1 + slot]? = some seen := by
      simpa [List.getElem?_take, beforeHead] using h'
    have offset : position - 1 = start - 1 + slot := by
      rw [fromPosition, ← Nat.sub_add_cancel positive, Nat.add_assoc, Nat.add_comm 1 slot,
        ← Nat.add_assoc, Nat.add_one_sub_one, Nat.add_one_sub_one]
    rw [offset, get, atSlot.1]
    exact ⟨record.1, congrArg some (Prod.ext rfl recordsEq)⟩

/-- CG1. A page issued after an Ok append reports exactly the acknowledged bytes at
    every position it covers in that append's span. -/
theorem acked_records_are_read_back
    {limits history start moves final acknowledgement reading epoch position records last fromLsn cap page}
    (trace : Trace limits history start moves final)
    (earlier : acknowledgement ∈ moves) (later : reading ∈ moves)
    (ordered : acknowledgement.call.response < reading.call.invocation)
    (ackAtom : acknowledgement.atom = .acknowledge)
    (appendOp : acknowledgement.call.op = .mut (.append epoch position records))
    (appendOk : acknowledgement.call.result = .ok (.position last))
    (readAtom : reading.atom = .whole) (readOp : reading.call.op = .obs (.read fromLsn cap))
    (readOk : reading.call.result = .ok (.page page))
    (i : Nat) (index : i < records.length) {bytes}
    (covered : (position - 1 + i + 1, bytes) ∈ page.records) :
    bytes = records[i] := by
  have time := in_real_time trace earlier later (by simp [appendOk, Response.unknown]) ordered
  obtain ⟨_, _, _, _, _, left, between, right⟩ := trace.between earlier later time
  have acknowledged := (ack_placement left ackAtom appendOp appendOk).2.2 i index
  obtain ⟨live, hs, _, _, _, _, _, _, pageEq⟩ :=
    page_sound (readOk ▸ (placed_observation right readOp readAtom).2.1)
  have old := (List.getElem?_eq_some_iff.mp acknowledged).choose
  have still := (between.progress.record old).trans acknowledged
  rw [pageEq] at covered
  obtain ⟨e, read⟩ := pageRecord_committed covered
  simp only [Nat.add_one_sub_one] at read
  rw [hs] at still
  exact congrArg Prod.snd (Option.some.inj (read.symm.trans still))

end Logkeeper.Contract
