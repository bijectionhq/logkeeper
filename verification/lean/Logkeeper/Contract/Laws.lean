import Logkeeper.Contract.Spec

namespace Logkeeper.Contract
open Spec (decideWith forbid rejectWhen addRecord)

@[simp] theorem sealRefuses_holder (current epoch : Epoch) (holder wanted : Holder) :
    Spec.Scalar.sealRefuses current epoch (decide (holder = wanted)) =
      decide (epoch < current ∨ (epoch = current ∧ holder ≠ wanted)) := by
  by_cases h : holder = wanted <;> simp [Spec.Scalar.sealRefuses, h]


abbrev Success (limits : Limits) (s : Stream) (session : Session) (op : Mut)
    (value : Value) (next : Stream) : Prop :=
  (Spec.decide limits s session op).success = some (value, next)

def SealLE (before after : Option (Epoch × Holder)) : Prop :=
  ∀ e holder, before = some (e, holder) →
    ∃ e' holder', after = some (e', holder') ∧
      (e < e' ∨ (e = e' ∧ holder = holder'))

theorem SealLE.refl (current : Option (Epoch × Holder)) : SealLE current current :=
  fun e holder h => ⟨e, holder, h, Or.inr ⟨rfl, rfl⟩⟩

theorem SealLE.trans {a b c} (ab : SealLE a b) (bc : SealLE b c) : SealLE a c := by
  intro e h ha
  obtain ⟨e', h', hb, earlier⟩ := ab e h ha
  obtain ⟨e'', h'', hc, later⟩ := bc e' h' hb
  refine ⟨e'', h'', hc, ?_⟩
  rcases earlier with l | ⟨rfl, rfl⟩
  · exact Or.inl (Nat.lt_of_lt_of_le l (later.elim Nat.le_of_lt (fun eq => Nat.le_of_eq eq.1)))
  · exact later

structure Progress (s next : Stream) : Prop where
  logPrefix : s.log <+: next.log
  floor : s.floor ≤ next.floor
  floorBound : s.floor ≤ s.head + 1 → next.floor ≤ next.head + 1
  sealOrder : SealLE s.sealed next.sealed
  terminal : ∀ size, s.ended = some size → next.ended = some size ∧ next.log = s.log

theorem Progress.refl (s : Stream) : Progress s s :=
  ⟨⟨[], by simp⟩, Nat.le_refl _, id, SealLE.refl _, fun _ h => ⟨h, rfl⟩⟩

theorem Progress.trans {a b c} (ab : Progress a b) (bc : Progress b c) : Progress a c :=
  ⟨ab.logPrefix.trans bc.logPrefix, Nat.le_trans ab.floor bc.floor, bc.floorBound ∘ ab.floorBound,
    ab.sealOrder.trans bc.sealOrder, fun size h =>
      let initial := ab.terminal size h
      let final := bc.terminal size initial.1
      ⟨final.1, final.2.trans initial.2⟩⟩

theorem Progress.head {s next} (h : Progress s next) : s.head ≤ next.head :=
  h.logPrefix.length_le

theorem Progress.record {s next} (h : Progress s next) {i : Nat} (index : i < s.head) :
    next.log[i]? = s.log[i]? := by
  obtain ⟨tail, ht⟩ := h.logPrefix
  rw [← ht, List.getElem?_append_left index]

theorem decideWith_success {rs value next v s} :
    (decideWith rs value next).success = some (v, s) ↔
      rs = [] ∧ v = value ∧ s = next := by
  cases rs <;> simp [decideWith, eq_comm, and_comm]

theorem forbid_nil (condition : Bool) (refusal : Refusal) :
    forbid condition refusal = [] ↔ condition = false := by cases condition <;> simp [forbid]

theorem rejectWhen_nil (condition : Bool) (error : Error) :
    rejectWhen condition error = [] ↔ condition = false := forbid_nil condition _

private theorem blt_false_of_le {a b : Nat} (h : b ≤ a) : Nat.blt a b = false := by
  cases bound : Nat.blt a b with
  | false => rfl
  | true => exact False.elim (Nat.not_lt_of_ge h (Nat.blt_eq.mp bound))

theorem writerRefusals_nil {s session epoch} :
    Spec.writerRefusals s session epoch = [] ↔
      session.mayWrite = true ∧ Spec.holds s.sealed session epoch = true := by
  simp [Spec.writerRefusals, List.append_eq_nil_iff, rejectWhen_nil, forbid_nil]

theorem holds_iff {sealed session epoch} :
    Spec.holds sealed session epoch = true ↔
      sealed = some (epoch, session.holder) ∧ session.holder.tenure = .writer := by
  cases sealed with
  | none => simp [Spec.holds, Spec.Scalar.holds]
  | some ballot =>
    obtain ⟨e, holder⟩ := ballot
    by_cases h : holder = session.holder <;> simp [Spec.holds, Spec.Scalar.holds, h]

theorem recordRefusals_bounds {limits s position r}
    (h : Spec.recordRefusals limits s position r = []) : 0 < position ∧ position ≤ s.head + 1 := by
  have guard := of_decide_eq_false ((rejectWhen_nil _ _).mp (List.append_eq_nil_iff.mp h).1)
  exact ⟨Nat.pos_of_ne_zero (fun hz => guard (.inr hz)), Nat.le_of_not_gt (fun hl => guard (.inl hl))⟩

structure PutFacts (s next : Stream) (session : Session) (epoch : Epoch) (position : Lsn)
    (bytes : Bytes) (value : Value) : Prop where
  bounds : s.floor ≤ position ∧ 0 < position ∧ position ≤ s.head + 1
  holds : Spec.holds s.sealed session epoch = true
  authorized : session.mayWrite = true
  exactRecord : next.log[position - 1]? = some (epoch, bytes)
  value : value = .position position
  progress : Progress s next
  sameFloor : next.floor = s.floor
  sameSeal : next.sealed = s.sealed
  sameEnd : next.ended = s.ended

theorem put_facts {limits s session epoch position bytes value next}
    (h : (Spec.put limits s session epoch position bytes).success = some (value, next)) :
    PutFacts s next session epoch position bytes value := by
  cases s with
  | absent => simp [Spec.put] at h
  | live live =>
    simp only [Spec.put, Spec.decidePut, decideWith_success, List.append_eq_nil_iff] at h
    obtain ⟨⟨⟨write, floor⟩, content⟩, rfl, rfl⟩ := h
    obtain ⟨authorized, held⟩ := writerRefusals_nil.mp write
    have floorOk : live.floor ≤ position := by
      have guard := (rejectWhen_nil _ _).mp floor
      cases h : Spec.Scalar.belowFloor position live.floor with
      | false =>
        exact Nat.le_of_not_gt fun bad => Bool.noConfusion (h.symm.trans (Nat.blt_eq.mpr bad))
      | true => simp [h] at guard
    obtain ⟨positive, bounded⟩ := recordRefusals_bounds content
    by_cases tail : position = live.head + 1
    · have atTail : position - 1 = live.log.length := by simp [tail, Live.head]
      have unfilled : live.log[position - 1]? = none := by simp [atTail]
      have openStream : live.ended = none := by
        unfold Spec.recordRefusals at content
        rw [unfilled, ite_eq_left tail] at content
        cases he : live.ended with
        | none => rfl
        | some size => simp [he, rejectWhen] at content
      simp only [tail, ↓reduceIte]
      refine ⟨⟨by simpa [tail, Stream.floor] using floorOk, Nat.zero_lt_succ _, Nat.le_refl _⟩, held, authorized, ?_, rfl, ?_,
        rfl, rfl, rfl⟩
      · simp [Stream.log, addRecord, Live.head]
      · refine ⟨⟨[(epoch, bytes)], rfl⟩, Nat.le_refl _, ?_, SealLE.refl _, ?_⟩
        · intro bound
          simp only [Stream.floor, Stream.head, Stream.log, addRecord, List.length_append,
            List.length_cons, List.length_nil]
          exact Nat.le_trans bound (Nat.le_succ _)
        · simp [Stream.ended, openStream]
    · have older : position - 1 < live.log.length := by
        change position ≤ live.log.length + 1 at bounded
        change position ≠ live.log.length + 1 at tail
        have lt := Nat.lt_of_le_of_ne bounded tail
        have h : position - 1 + 1 < live.log.length + 1 := by
          rwa [Nat.sub_add_cancel positive]
        exact Nat.lt_of_add_lt_add_right h
      have stored : live.log[position - 1]? = some (epoch, bytes) := by
        have same := (List.append_eq_nil_iff.mp content).2
        rw [List.getElem?_eq_getElem older] at same
        have equal : live.log[position - 1] = (epoch, bytes) := by
          simpa [rejectWhen_nil] using same
        simp [List.getElem?_eq_getElem older, equal]
      simpa only [tail, ↓reduceIte] using
        (show PutFacts (.live live) (.live live) session epoch position bytes (.position position) from
          ⟨⟨floorOk, positive, bounded⟩, held, authorized, stored, rfl, Progress.refl _, rfl, rfl, rfl⟩)

theorem scan_nonempty (limits : Limits) (session : Session) (epoch : Epoch)
    (position : Lsn) (s : Stream) (records : List Bytes) :
    (Spec.scan limits session epoch position s records).1 ≠ [] := by
  cases records with
  | nil => simp [Spec.scan]
  | cons bytes rest =>
    cases h : (Spec.put limits s session epoch position bytes).success with
    | none => simp [Spec.scan, h]
    | some result => obtain ⟨value, next⟩ := result; simp [Spec.scan, h]

theorem scan_progress {limits session epoch position s records next}
    (h : next ∈ (Spec.scan limits session epoch position s records).1) :
    Progress s next ∧ next.floor = s.floor ∧ next.sealed = s.sealed ∧ next.ended = s.ended := by
  induction records generalizing s position with
  | nil =>
    simp [Spec.scan] at h
    subst next
    exact ⟨Progress.refl _, rfl, rfl, rfl⟩
  | cons bytes rest ih =>
    cases hs : (Spec.put limits s session epoch position bytes).success with
    | none =>
      simp [Spec.scan, hs] at h
      subst next
      exact ⟨Progress.refl _, rfl, rfl, rfl⟩
    | some result =>
      obtain ⟨value, afterPut⟩ := result
      simp [Spec.scan, hs] at h
      rcases h with rfl | inTail
      · exact ⟨Progress.refl _, rfl, rfl, rfl⟩
      · have first := put_facts hs
        obtain ⟨after, floor, sealed, ended⟩ := ih inTail
        exact ⟨first.progress.trans after, floor.trans first.sameFloor, sealed.trans first.sameSeal,
          ended.trans first.sameEnd⟩

theorem scan_last_mem (limits : Limits) (session : Session) (epoch : Epoch)
    (position : Lsn) (s : Stream) (records : List Bytes) :
    ((Spec.scan limits session epoch position s records).1.getLast?.getD s) ∈
      (Spec.scan limits session epoch position s records).1 := by
  cases h : (Spec.scan limits session epoch position s records).1.getLast? with
  | none => exact False.elim (scan_nonempty limits session epoch position s records
      (List.getLast?_eq_none_iff.mp h))
  | some last => simpa [h] using List.mem_of_getLast? h

theorem put_refusal_nonempty {limits s session epoch position bytes}
    (h : (Spec.put limits s session epoch position bytes).success = none) :
    (Spec.put limits s session epoch position bytes).refusals ≠ [] := by
  cases s with
  | absent => simp [Spec.put, Spec.absentRefusals]
  | live l =>
    simp only [Spec.put, Spec.decidePut, decideWith] at *
    split at h <;> simp_all

/-- CS12. The scan is a left fold of the single-record decision, with every prefix retained. -/
theorem append_is_fold_of_put {limits s session epoch position records value next} :
    Success limits s session (.append epoch position records) value next ↔
      Spec.argOk limits position records = true ∧
        (Spec.scan limits session epoch position s records).2 = [] ∧
        value = .position (position + records.length - 1) ∧
        next = (Spec.scan limits session epoch position s records).1.getLast?.getD s := by
  simp only [Success, Spec.decide, Spec.decideAppend, decideWith_success, List.append_eq_nil_iff,
    Spec.argOk, List.isEmpty_iff]
  generalize hs : Spec.scan limits session epoch position s records = scan
  obtain ⟨states, stopped⟩ := scan
  simp only
  constructor
  · rintro ⟨⟨args, state⟩, value, next⟩
    refine ⟨args, ?_, value, next⟩
    by_cases h : stopped = []
    · exact h
    · simp [List.isEmpty_iff, h] at state
  · rintro ⟨args, rfl, value, next⟩
    have nonempty : records ≠ [] := by
      rintro rfl
      simp [Spec.argRefusals, Spec.Scalar.argOk, forbid] at args
    simpa [List.isEmpty_iff, nonempty] using And.intro args (And.intro value next)

theorem argOk_nonempty {limits position records}
    (h : Spec.argOk limits position records = true) : records ≠ [] := by
  rintro rfl
  simp [Spec.argOk, Spec.argRefusals, Spec.Scalar.argOk, forbid] at h

theorem scan_first {limits session epoch position s bytes records}
    (h : (Spec.scan limits session epoch position s (bytes :: records)).2 = []) :
    ∃ value next, (Spec.put limits s session epoch position bytes).success = some (value, next) := by
  cases hs : (Spec.put limits s session epoch position bytes).success with
  | none => exact False.elim (put_refusal_nonempty hs (by simpa [Spec.scan, hs] using h))
  | some result => obtain ⟨value, next⟩ := result; exact ⟨value, next, rfl⟩

theorem scan_success_cons {limits session epoch position s bytes records value mid}
    (h : (Spec.put limits s session epoch position bytes).success = some (value, mid)) :
    (Spec.scan limits session epoch position s (bytes :: records)).1.getLast?.getD s =
      (Spec.scan limits session epoch (position + 1) mid records).1.getLast?.getD mid := by
  rw [Spec.scan, h]
  simp only
  rw [List.getLast?_cons_of_ne_nil (scan_nonempty limits session epoch (position + 1) mid records)]
  cases hlast : (Spec.scan limits session epoch (position + 1) mid records).1.getLast? with
  | none => exact False.elim (scan_nonempty limits session epoch (position + 1) mid records
      (List.getLast?_eq_none_iff.mp hlast))
  | some last => rfl

theorem scan_exact {limits session epoch position s records}
    (h : (Spec.scan limits session epoch position s records).2 = [])
    (i : Nat) (index : i < records.length) :
    let next := (Spec.scan limits session epoch position s records).1.getLast?.getD s
    next.log[position - 1 + i]? = some (epoch, records[i]) := by
  induction records generalizing s position i with
  | nil => simp at index
  | cons bytes records ih =>
    obtain ⟨value, mid, step⟩ := scan_first h
    have facts := put_facts step
    have rest : (Spec.scan limits session epoch (position + 1) mid records).2 = [] := by
      simpa [Spec.scan, step] using h
    dsimp
    rw [scan_success_cons step]
    cases i with
    | zero =>
      have progressed := (scan_progress (scan_last_mem limits session epoch (position + 1) mid records)).1
      have filled : position - 1 < mid.head := (List.getElem?_eq_some_iff.mp facts.exactRecord).choose
      simpa [progressed.record filled] using facts.exactRecord
    | succ i =>
      have hi : i < records.length := Nat.lt_of_succ_lt_succ index
      have atEq : position - 1 + (i + 1) = position + 1 - 1 + i := by
        calc
          _ = (position - 1 + 1) + i := by ac_rfl
          _ = _ := by simp [Nat.sub_add_cancel facts.bounds.2.1]
      rw [atEq]
      exact ih rest i hi

/-- CS8. A successful batch covers each submitted epoch and payload at its exact index. -/
theorem append_exact {limits s session epoch position records last next}
    (h : Success limits s session (.append epoch position records) (.position last) next) :
    last = position + records.length - 1 ∧
      ∀ i (index : i < records.length), next.log[position - 1 + i]? = some (epoch, records[i]) := by
  obtain ⟨_, folded, value, rfl⟩ := append_is_fold_of_put.mp h
  exact ⟨Value.position.inj value, scan_exact folded⟩

theorem append_first {limits s session epoch position records value next}
    (h : Success limits s session (.append epoch position records) value next) :
    ∃ bytes v mid, (Spec.put limits s session epoch position bytes).success = some (v, mid) := by
  obtain ⟨args, folded, _, _⟩ := append_is_fold_of_put.mp h
  cases records with
  | nil => exact False.elim (argOk_nonempty args rfl)
  | cons bytes records =>
    obtain ⟨v, mid, admitted⟩ := scan_first folded
    exact ⟨bytes, v, mid, admitted⟩

/-- CS11. A success starts in the retained contiguous interval or at its next free LSN. -/
theorem conditional {limits s session epoch position records value next}
    (h : Success limits s session (.append epoch position records) value next) :
    s.floor ≤ position ∧ 0 < position ∧ position ≤ s.head + 1 := by
  obtain ⟨_, _, _, first⟩ := append_first h
  exact (put_facts first).bounds

theorem put_retry {limits s session epoch position bytes}
    (auth : session.mayWrite = true) (held : Spec.holds s.sealed session epoch = true)
    (floor : s.floor ≤ position) (positive : 0 < position)
    (same : s.log[position - 1]? = some (epoch, bytes)) :
    (Spec.put limits s session epoch position bytes).success = some (.position position, s) := by
  cases s with
  | absent => simp [Stream.log] at same
  | live l =>
    have within : position - 1 < l.log.length := (List.getElem?_eq_some_iff.mp same).choose
    have beforeTail : position < l.head + 1 := by
      have advanced := Nat.add_lt_add_right within 1
      rwa [Nat.sub_add_cancel positive] at advanced
    have noGap : ¬ l.head + 1 < position := Nat.not_lt_of_ge (Nat.le_of_lt beforeTail)
    have notTail : position ≠ l.head + 1 := Nat.ne_of_lt beforeTail
    have floorOk : Nat.blt position l.floor = false := blt_false_of_le floor
    change l.log[position - 1]? = _ at same
    change Spec.holds l.sealed session epoch = true at held
    simp [Spec.put, Spec.decidePut, decideWith_success, List.append_eq_nil_iff, writerRefusals_nil,
      Spec.recordRefusals, Spec.Scalar.putGap, Spec.Scalar.belowFloor, rejectWhen_nil,
      auth, held, floorOk, noGap, Nat.ne_of_gt positive, same, notTail]

theorem scan_retry {limits s session epoch position records}
    (auth : session.mayWrite = true) (held : Spec.holds s.sealed session epoch = true)
    (floor : s.floor ≤ position) (positive : 0 < position)
    (same : ∀ i (hi : i < records.length), s.log[position - 1 + i]? = some (epoch, records[i])) :
    let scanned := Spec.scan limits session epoch position s records
    scanned.2 = [] ∧ scanned.1.getLast?.getD s = s := by
  induction records generalizing position with
  | nil => simp [Spec.scan]
  | cons bytes records ih =>
    have step : (Spec.put limits s session epoch position bytes).success = some (.position position, s) :=
      put_retry auth held floor positive (same 0 (Nat.zero_lt_succ _))
    have moved := ih (position := position + 1) (Nat.le_trans floor (Nat.le_succ _))
      (Nat.zero_lt_succ _) (by
        intro i hi
        have eq : position + 1 - 1 + i = position - 1 + (i + 1) := by
          calc
            _ = (position - 1 + 1) + i := by simp [Nat.sub_add_cancel positive]
            _ = _ := by ac_rfl
        rw [eq]
        exact same (i + 1) (Nat.succ_lt_succ hi))
    dsimp
    rw [scan_success_cons step]
    exact ⟨by simpa [Spec.scan, step] using moved.1, moved.2⟩

/-- CS9. Appending again under the same retained seal returns the original last LSN. -/
theorem identical_retry {limits s first later session epoch position records last}
    (written : Success limits s session (.append epoch position records) (.position last) first)
    (after : Progress first later) (held : Spec.holds later.sealed session epoch = true)
    (retained : later.floor ≤ position) :
    Success limits later session (.append epoch position records) (.position last) later := by
  obtain ⟨_, _, _, step⟩ := append_first written
  have facts := put_facts step
  obtain ⟨lastEq, exactAt⟩ := append_exact written
  have same := scan_retry (limits := limits) facts.authorized held retained facts.bounds.2.1
    (records := records) (by
      intro i hi
      have earlier := exactAt i hi
      have bound : position - 1 + i < first.head := (List.getElem?_eq_some_iff.mp earlier).choose
      exact (after.record bound).trans earlier)
  exact append_is_fold_of_put.mpr
    ⟨(append_is_fold_of_put.mp written).1, same.1, congrArg Value.position lastEq, same.2.symm⟩

theorem seal_success {limits live session epoch guard value next}
    (h : Success limits (.live live) session (.seal epoch guard) value next) :
    value = .position live.head ∧ next = .live { live with sealed := some (epoch, session.holder) } ∧
      session.authorized = true ∧ SealLE live.sealed next.sealed := by
  obtain ⟨refusals, rfl, rfl⟩ := decideWith_success.mp h
  simp only [Spec.sealRefusals, List.append_eq_nil_iff, rejectWhen_nil, forbid_nil] at refusals
  refine ⟨rfl, rfl, by simpa using refusals.1, ?_⟩
  intro e holder installed
  refine ⟨epoch, session.holder, rfl, ?_⟩
  have hs := refusals.2
  simp only [installed, Option.any_some, sealRefuses_holder] at hs
  have noFence : ¬ (epoch < e ∨ epoch = e ∧ holder ≠ session.holder) := of_decide_eq_false hs
  by_cases same : e = epoch
  · exact .inr ⟨same, Classical.byContradiction (fun h => noFence (.inr ⟨same.symm, h⟩))⟩
  · exact .inl (Nat.lt_of_le_of_ne (Nat.le_of_not_gt (fun h => noFence (.inl h))) same)

theorem trim_success {limits live session epoch through value next}
    (h : Success limits (.live live) session (.trim epoch through) value next) :
    value = .unit ∧ next = .live { live with floor := max live.floor (through + 1) } ∧
      session.mayWrite = true ∧ Spec.holds live.sealed session epoch = true ∧ through ≤ live.head := by
  obtain ⟨reasons, rfl, rfl⟩ := decideWith_success.mp h
  have auth := writerRefusals_nil.mp (List.append_eq_nil_iff.mp reasons).1
  have bounded : through ≤ live.head := by
    have h := (rejectWhen_nil _ _).mp (List.append_eq_nil_iff.mp reasons).2
    exact Nat.le_of_not_gt fun bad => Bool.noConfusion (h.symm.trans (Nat.blt_eq.mpr bad))
  exact ⟨rfl, rfl, auth.1, auth.2, bounded⟩

theorem end_success {limits live session epoch size value next}
    (h : Success limits (.live live) session (.endStream epoch size) value next) :
    value = .unit ∧ next = .live { live with ended := some size } ∧
      session.mayWrite = true ∧ Spec.holds live.sealed session epoch = true ∧
      size = live.head ∧ (live.ended = none ∨ live.ended = some size) := by
  obtain ⟨reasons, rfl, rfl⟩ := decideWith_success.mp h
  have auth := writerRefusals_nil.mp (List.append_eq_nil_iff.mp reasons).1
  have guard := (List.append_eq_nil_iff.mp reasons).2
  refine ⟨rfl, rfl, auth.1, auth.2, ?_⟩
  cases hEnd : live.ended with
  | none =>
    simp [hEnd, rejectWhen_nil, Spec.Scalar.equalSize] at guard
    exact ⟨guard.symm, .inl rfl⟩
  | some z =>
    simp [hEnd, List.append_eq_nil_iff, rejectWhen_nil, Spec.Scalar.equalSize] at guard
    exact ⟨(guard.2 guard.1).symm, .inr (congrArg some guard.1)⟩

theorem create_success {limits s session id value next}
    (h : Success limits s session (.create id) value next) :
    value = .stream id ∧ next = Spec.createState s ∧
      session.mayWrite = true ∧ s.ended = none := by
  obtain ⟨refusals, valueEq, nextEq⟩ := decideWith_success.mp h
  have parts := List.append_eq_nil_iff.mp refusals
  exact ⟨valueEq, nextEq, by simpa [rejectWhen_nil] using parts.1, by cases hEnd : s.ended <;> simp_all [Spec.Scalar.decideCreate]⟩

theorem success_progress {limits s session op value next}
    (h : Success limits s session op value next) : Progress s next := by
  cases op with
  | create id =>
    obtain ⟨_, rfl, _, _⟩ := create_success h
    cases s with
    | absent => exact ⟨⟨[], rfl⟩, Nat.le_refl _, fun bound => bound, SealLE.refl _, by simp [Stream.ended]⟩
    | live l => exact .refl _
  | append epoch position records =>
    obtain ⟨_, _, _, rfl⟩ := append_is_fold_of_put.mp h
    exact (scan_progress (scan_last_mem limits session epoch position s records)).1
  | «seal» =>
    cases s with
    | absent => simp [Success, Spec.decide] at h
    | live live =>
      obtain ⟨_, rfl, _, advanced⟩ := seal_success h
      exact ⟨⟨[], by simp [Stream.log]⟩, Nat.le_refl _, id, advanced, fun _ old => ⟨old, rfl⟩⟩
  | trim epoch through =>
    cases s with
    | absent => simp [Success, Spec.decide] at h
    | live live =>
      obtain ⟨_, rfl, _, _, bounded⟩ := trim_success h
      refine ⟨⟨[], by simp [Stream.log]⟩, Nat.le_max_left _ _, ?_, SealLE.refl _, fun _ h => ⟨h, rfl⟩⟩
      intro floor
      exact Nat.max_le.mpr ⟨floor, Nat.succ_le_succ bounded⟩
  | endStream epoch size =>
    cases s with
    | absent => simp [Success, Spec.decide] at h
    | live live =>
      obtain ⟨_, rfl, _, _, _, terminal⟩ := end_success h
      refine ⟨⟨[], by simp [Stream.log]⟩, Nat.le_refl _, id, SealLE.refl _, ?_⟩
      intro n hn
      rcases terminal with impossible | previous
      · simp [Stream.ended, impossible] at hn
      · exact ⟨previous.symm.trans hn, rfl⟩

theorem effects_progress {limits s session op next}
    (h : next ∈ Spec.effects limits s session op) : Progress s next := by
  cases op with
  | append epoch position records =>
    simp only [Spec.effects] at h
    split at h
    · exact (scan_progress h).1
    · simp at h
      subst next
      exact .refl _
  | create id | «seal» id _ | trim id _ | endStream id _ =>
    simp only [Spec.effects, List.mem_cons, Option.mem_toList, Option.map_eq_some_iff] at h
    rcases h with rfl | ⟨⟨value, next'⟩, result, rfl⟩
    · exact .refl _
    · exact success_progress result

/-- CS1. Every admitted effect extends the committed prefix. -/
theorem log_grows {limits s session op next} (h : next ∈ Spec.effects limits s session op) :
    s.log <+: next.log := (effects_progress h).logPrefix

inductive Evolution (limits : Limits) : Stream → Stream → Prop
  | refl (s : Stream) : Evolution limits s s
  | success {s mid next session op value} :
      Evolution limits s mid → Success limits mid session op value next → Evolution limits s next
  | effect {s mid next session op} :
      Evolution limits s mid → next ∈ Spec.effects limits mid session op → Evolution limits s next

theorem Evolution.progress {limits s next} (path : Evolution limits s next) : Progress s next := by
  induction path with
  | refl => exact .refl _
  | success _ step ih => exact ih.trans (success_progress step)
  | effect _ step ih => exact ih.trans (effects_progress step)

/-- CS2. Every existing position has the same epoch and bytes in a successor. -/
theorem position_immutable {limits s next} (path : Evolution limits s next) {i : Nat} (hi : i < s.head) :
    next.log[i]? = s.log[i]? := path.progress.record hi

/-- CS3. Definite refusals exclude success. A history applies them as stuttering steps. -/
theorem refusal_is_definite (limits : Limits) (s : Stream) (session : Session) (op : Mut) :
    (Spec.decide limits s session op).refusals ≠ [] ↔
      (Spec.decide limits s session op).success = none := by
  have decision (rs : List Refusal) (v : Value) (next : Stream) :
      (decideWith rs v next).refusals ≠ [] ↔ (decideWith rs v next).success = none := by
    cases rs <;> simp [decideWith]
  cases op with
  | create => exact decision _ _ _
  | append =>
    simp only [Spec.decide, Spec.decideAppend]
    split <;> exact decision _ _ _
  | «seal» | trim | endStream =>
    cases s
    · simp [Spec.decide, Spec.absentRefusals]
    · exact decision _ _ _

/-- CS4. The floor is monotone, stays bounded, and a change identifies a held writer trim. -/
theorem floor_monotone_bounded {limits s session op value next}
    (h : Success limits s session op value next) (bound : s.floor ≤ s.head + 1) :
    (s.floor ≤ next.floor ∧ next.floor ≤ next.head + 1) ∧
      (s.floor ≠ next.floor → ∃ epoch through, op = .trim epoch through ∧
        Spec.holds s.sealed session epoch = true) := by
  have progress := success_progress h
  refine ⟨⟨progress.floor, progress.floorBound bound⟩, ?_⟩
  intro changed
  cases op with
  | create =>
    obtain ⟨_, rfl, _, _⟩ := create_success h
    cases s <;> exact False.elim (changed rfl)
  | append epoch position records =>
    obtain ⟨_, _, _, rfl⟩ := append_is_fold_of_put.mp h
    exact False.elim (changed (scan_progress (scan_last_mem limits session epoch position s records)).2.1.symm)
  | «seal» =>
    cases s with
    | absent => simp [Success, Spec.decide] at h
    | live l =>
      obtain ⟨_, rfl, _, _⟩ := seal_success h
      exact False.elim (changed rfl)
  | trim epoch through =>
    cases s with
    | absent => simp [Success, Spec.decide] at h
    | live l => exact ⟨epoch, through, rfl, (trim_success h).2.2.2.1⟩
  | endStream =>
    cases s with
    | absent => simp [Success, Spec.decide] at h
    | live l =>
      obtain ⟨_, rfl, _, _⟩ := end_success h
      exact False.elim (changed rfl)

/-- CS5. A competing holder at the same epoch receives a definite fence. -/
theorem seal_order {limits live session epoch guard holder}
    (installed : live.sealed = some (epoch, holder)) (different : holder ≠ session.holder) :
    .fenced ∈ (Spec.decide limits (.live live) session (.seal epoch guard)).refusals := by
  simp [Spec.decide, decideWith, Spec.sealRefusals, installed, different, forbid]

/-- CS6. Append, trim, and end require this session's full writer seal. -/
theorem mutation_requires_seal {limits s session op value next epoch}
    (h : Success limits s session op value next)
    (mutation : (∃ position records, op = .append epoch position records) ∨
      (∃ through, op = .trim epoch through) ∨ (∃ size, op = .endStream epoch size)) :
    Spec.holds s.sealed session epoch = true := by
  rcases mutation with ⟨_, _, rfl⟩ | ⟨_, rfl⟩ | ⟨_, rfl⟩
  · obtain ⟨_, _, _, step⟩ := append_first h
    exact (put_facts step).holds
  · cases s with
    | absent => simp [Success, Spec.decide] at h
    | live l => exact (trim_success h).2.2.2.1
  · cases s with
    | absent => simp [Success, Spec.decide] at h
    | live l => exact (end_success h).2.2.2.1

/-- CS7. Seal reports the current head and appends no record. -/
theorem seal_returns_head {limits s session epoch guard value next}
    (h : Success limits s session (.seal epoch guard) value next) :
    value = .position s.head ∧ next.log = s.log := by
  cases s with
  | absent => simp [Success, Spec.decide] at h
  | live l =>
    obtain ⟨rfl, rfl, _, _⟩ := seal_success h
    exact ⟨rfl, rfl⟩

theorem divergent_cannot_succeed {limits s session epoch position records value next i}
    (index : i < records.length) (overlap : position - 1 + i < s.head)
    (different : s.log[position - 1 + i]? ≠ some (epoch, records[i])) :
    ¬ Success limits s session (.append epoch position records) value next := by
  intro h
  obtain ⟨_, _, rfl, _⟩ := append_is_fold_of_put.mp h
  exact different (((success_progress h).record overlap).symm.trans ((append_exact h).2 i index))

/-- CS13. Trimming never needs quota and succeeds only through an existing LSN. -/
theorem trim_never_full {limits s session epoch through} :
    .exact .full ∉ (Spec.decide limits s session (.trim epoch through)).refusals ∧
      ∀ value next, Success limits s session (.trim epoch through) value next → through ≤ s.head := by
  cases s with
  | absent => simp [Success, Spec.decide, Spec.absentRefusals, rejectWhen, forbid]
  | live l =>
    refine ⟨?_, fun _ _ h => (trim_success h).2.2.2.2⟩
    simp [Spec.decide, decideWith, Spec.writerRefusals, rejectWhen, forbid]

/-- CS14. End is permanent through every subsequent accepted effect. -/
theorem end_terminal {limits s next size}
    (path : Evolution limits s next) (ended : s.ended = some size) :
    next.ended = some size ∧ next.log = s.log := path.progress.terminal size ended

theorem end_at_head {limits s session epoch size value next}
    (h : Success limits s session (.endStream epoch size) value next) :
    size = s.head ∧ next.ended = some size := by
  cases s with
  | absent => simp [Success, Spec.decide] at h
  | live l =>
    obtain ⟨_, rfl, _, _, sizeEq, _⟩ := end_success h
    exact ⟨sizeEq, rfl⟩

theorem create_ended {limits s session id size} (ended : s.ended = some size) :
    .exact (.ended size) ∈ (Spec.decide limits s session (.create id)).refusals := by
  simp [Spec.decide, decideWith, Spec.Scalar.decideCreate, ended]

/-- CS15. On an existing unended stream, create is idempotent and returns its address. -/
theorem create_idempotent {limits session live id}
    (auth : session.mayWrite = true) (openStream : live.ended = none) :
    Success limits (.live live) session (.create id) (.stream id) (.live live) := by
  simp [Success, Spec.decide, decideWith_success, rejectWhen_nil, auth, Stream.ended, openStream, Spec.createState, Spec.Scalar.decideCreate]

/-- CS17. A session without the required credential cannot mutate the stream. -/
theorem unauthorized_changes_nothing {limits s session op}
    (auth : session.authorized = false) :
    (Spec.decide limits s session op).success = none ∧
      (s ≠ .absent → .exact .unauthorized ∈ (Spec.decide limits s session op).refusals) := by
  have noWrite : session.mayWrite = false := by simp [Session.mayWrite, auth]
  cases op with
  | create id => simp [Spec.decide, decideWith, rejectWhen, forbid, noWrite]
  | «seal» =>
    cases s <;> simp [Spec.decide, decideWith, Spec.sealRefusals, rejectWhen, forbid, auth]
  | trim epoch through =>
    cases s <;> simp [Spec.decide, decideWith, Spec.writerRefusals, rejectWhen, forbid, noWrite]
  | endStream epoch size =>
    cases s <;> simp [Spec.decide, decideWith, Spec.writerRefusals, rejectWhen, forbid, noWrite]
  | append epoch position bytes =>
    constructor
    · cases h : (Spec.decide limits s session (.append epoch position bytes)).success with
      | none => rfl
      | some pair =>
        obtain ⟨value, next⟩ := pair
        obtain ⟨bytes, v, mid, first⟩ := append_first h
        exact Bool.noConfusion (noWrite.symm.trans (put_facts first).authorized)
    · intro existsStream
      cases s with
      | absent => exact False.elim (existsStream rfl)
      | live l =>
        cases bytes <;> simp [Spec.decide, Spec.decideAppend, Spec.scan,
          Spec.appendRefusals, Spec.put, Spec.decidePut, decideWith, Spec.writerRefusals,
          noWrite, rejectWhen, forbid]

theorem seal_admitted {limits live session epoch guard}
    (admitted : Spec.decideSeal live.sealed session epoch = true) :
    Success limits (.live live) session (.seal epoch guard) (.position live.head)
      (.live { live with sealed := some (epoch, session.holder) }) := by
  cases current : live.sealed with
  | none =>
    simp [Spec.decideSeal, current] at admitted
    simp [Success, Spec.decide, decideWith_success, Spec.sealRefusals,
      rejectWhen_nil, forbid_nil, current, admitted]
  | some ballot =>
    obtain ⟨e, holder⟩ := ballot
    simp [Spec.decideSeal, current] at admitted
    obtain ⟨auth, order⟩ := admitted
    simp only [Success, Spec.decide, decideWith_success, Spec.sealRefusals, current,
      List.append_eq_nil_iff, rejectWhen_nil, forbid_nil, Option.any_some, sealRefuses_holder,
      decide_eq_false_iff_not, and_true]
    exact ⟨by simpa using auth, fun fence => by
      rcases fence with low | ⟨requal, other⟩
      · rcases order with high | ⟨equal, _⟩
        · exact Nat.lt_asymm low high
        · exact (Nat.ne_of_lt low) equal.symm
      · rcases order with high | ⟨_, equal⟩
        · exact (Nat.ne_of_lt high) requal.symm
        · exact other equal⟩

theorem trim_admitted {limits live session epoch through}
    (admitted : Spec.decideTrim live session epoch through = true) :
    Success limits (.live live) session (.trim epoch through) .unit
      (.live { live with floor := max live.floor (through + 1) }) := by
  simp [Spec.decideTrim] at admitted
  exact decideWith_success.mpr ⟨List.append_eq_nil_iff.mpr ⟨writerRefusals_nil.mpr admitted.1,
    (rejectWhen_nil _ _).mpr (blt_false_of_le admitted.2)⟩, rfl, rfl⟩

theorem seal_after_end {limits live session epoch guard size}
    (ended : live.ended = some size) (final : live.head = size)
    (admitted : Spec.decideSeal live.sealed session epoch = true) :
    Success limits (.live live) session (.seal epoch guard) (.position size)
      (.live { live with sealed := some (epoch, session.holder), ended := some size }) := by
  have h := seal_admitted (limits := limits) (guard := guard) admitted
  simpa [final, ended] using h

theorem trim_after_end {limits live session epoch through size}
    (ended : live.ended = some size) (admitted : Spec.decideTrim live session epoch through = true) :
    Success limits (.live live) session (.trim epoch through) .unit
      (.live { live with floor := max live.floor (through + 1), ended := some size }) := by
  simpa [ended] using trim_admitted (limits := limits) admitted

theorem shadow_bounds_sound {live head floor ended}
    (h : Spec.shadowBounds live head floor ended = true) :
    head ≤ live.head ∧ 1 ≤ floor ∧ floor ≤ live.floor ∧ floor ≤ head + 1 ∧
      (ended = true → live.ended = some head) := by
  cases ended <;> simpa [Spec.shadowBounds, Nat.le_min, and_assoc] using h

theorem linearizable_view_projection {s seals session v}
    (h : Spec.permits s seals session (.head .linearizable) (.ok (.view v)) = true) :
    ∃ live, s = .live live ∧
      let exact := Spec.view live session
      v = { exact with retainedBytes := if exact.mine then exact.retainedBytes else v.retainedBytes } := by
  cases s with
  | absent => simp [Spec.permits] at h
  | live l => exact ⟨l, rfl, of_decide_eq_true h⟩

theorem mine_is_holder {live session}
    (h : (Spec.view live session).mine = true) :
    ∃ e, live.sealed = some (e, session.holder) := by
  cases hs : live.sealed with
  | none => simp [Spec.view, hs] at h
  | some ballot =>
    obtain ⟨e, holder⟩ := ballot
    simp [Spec.view, hs] at h
    exact ⟨e, congrArg (fun p => some (e, p)) h.1⟩

/-- CS16. Acknowledged observations are bounded by a committed snapshot and installed seals. -/
theorem views_sound {s seals session v}
    (h : Spec.permits s seals session (.head .acknowledged) (.ok (.view v)) = true) :
    ∃ live, s = .live live ∧ v.head ≤ live.head ∧ 1 ≤ v.floor ∧
      v.floor ≤ live.floor ∧ v.floor ≤ v.head + 1 ∧
      (v.ended = true → live.ended = some v.head) ∧ v.mine = false ∧
      Spec.epochLE v.epoch (live.sealed.map Prod.fst) = true ∧
      ((Spec.view live session).mine = true →
        v.retainedBytes = some (Spec.retained live.log v.floor v.head)) := by
  cases s with
  | absent => simp [Spec.permits] at h
  | live l =>
    simp only [Spec.permits, Bool.and_eq_true] at h
    obtain ⟨⟨⟨⟨shadow, epoch⟩, mine⟩, _⟩, retained⟩ := h
    obtain ⟨head, pos, floor, bound, finished⟩ := shadow_bounds_sound shadow
    refine ⟨l, rfl, head, pos, floor, bound, finished, by simpa using mine, epoch, ?_⟩
    intro holder
    simpa [holder] using retained

theorem page_sound {s seals session start max p}
    (h : Spec.permits s seals session (.read start max) (.ok (.page p)) = true) :
    ∃ live, s = .live live ∧ p.head ≤ live.head ∧ 1 ≤ p.floor ∧
      p.floor ≤ live.floor ∧ p.floor ≤ p.head + 1 ∧
      (p.ended = true → live.ended = some p.head) ∧ p.floor ≤ start ∧
      p.records = Spec.pageRecords live.log p.head start max := by
  cases s with
  | absent => simp [Spec.permits] at h
  | live l =>
    simp only [Spec.permits, Bool.and_eq_true, Nat.ble_eq, decide_eq_true_eq] at h
    obtain ⟨head, pos, floor, bound, finished⟩ := shadow_bounds_sound h.1.1
    exact ⟨l, rfl, head, pos, floor, bound, finished, h.1.2, h.2⟩

theorem trimmed_sound {s seals session start max floor}
    (h : Spec.permits s seals session (.read start max) (.err (.trimmed floor)) = true) :
    start < floor ∧ floor ≤ s.floor := by
  cases s <;> simp_all [Spec.permits, Stream.floor]

theorem success_is_effect {limits s session op value next}
    (h : Success limits s session op value next) : next ∈ Spec.effects limits s session op := by
  cases op with
  | append epoch position records =>
    obtain ⟨args, _, _, rfl⟩ := append_is_fold_of_put.mp h
    simpa [Spec.effects, args] using scan_last_mem limits session epoch position s records
  | create | «seal» | trim | endStream =>
    simp [Spec.effects, h]

/-- CS10. An overlapped record with a different epoch or bytes admits a conflict. -/
theorem divergence_conflicts {limits s session epoch position records i}
    (index : i < records.length) (overlap : position - 1 + i < s.head)
    (different : s.log[position - 1 + i]? ≠ some (epoch, records[i])) :
    .exact (.conflict s.head) ∈ (Spec.decide limits s session (.append epoch position records)).refusals := by
  have failed : (Spec.scan limits session epoch position s records).2 ≠ [] := by
    intro complete
    have progress := (scan_progress (scan_last_mem limits session epoch position s records)).1
    exact different ((progress.record overlap).symm.trans (scan_exact complete i index))
  cases s with
  | absent => simp [Stream.head, Stream.log] at overlap
  | live live =>
    let seen := (live.log.drop (position - 1)).take records.length
    have shown : i < seen.length := by
      simp only [seen, List.length_take, List.length_drop]
      have older : position - 1 + i < live.log.length := overlap
      exact Nat.lt_min.mpr ⟨index, Nat.lt_sub_of_add_lt (by rwa [Nat.add_comm] at older)⟩
    have mismatch : seen ≠ (records.take seen.length).map (epoch, ·) := by
      intro compares
      have eq := congrArg (fun rs : List Record => rs[i]?) compares
      apply different
      have left : seen[i]? = live.log[position - 1 + i]? := by
        simp [seen, List.getElem?_drop, index]
      have right : ((records.take seen.length).map (epoch, ·))[i]? = some (epoch, records[i]) := by
        simp only [List.getElem?_map, List.getElem?_take, shown, ↓reduceIte,
          List.getElem?_eq_getElem index, Option.map_some]
      exact left.symm.trans (eq.trans right)
    have includes :
        .exact (.conflict live.head) ∈ Spec.appendStateRefusals limits live position epoch records := by
      have guard : (decide (live.head + 1 < position ∨ position = 0 ∨
          seen ≠ (records.take seen.length).map (epoch, ·))) = true :=
        decide_eq_true (.inr (.inr mismatch))
      dsimp only [seen] at guard
      unfold Spec.appendStateRefusals
      apply List.mem_append_left
      apply List.mem_append_left
      simp only [rejectWhen, forbid, guard, ↓reduceIte, List.mem_singleton]
    change .exact (.conflict live.head) ∈ (Spec.decide limits (.live live) session
      (.append epoch position records)).refusals
    simp only [Spec.decide, Spec.decideAppend, decideWith]
    generalize h : Spec.scan limits session epoch position (.live live) records = scanned at *
    obtain ⟨states, stopped⟩ := scanned
    have stop : stopped.isEmpty = false := by cases stopped <;> simp_all
    simp [stop, Spec.appendRefusals, includes]

theorem acknowledged_tenure_witness {s seals session v epoch tenure}
    (h : Spec.permits s seals session (.head .acknowledged) (.ok (.view v)) = true)
    (seenEpoch : v.epoch = some epoch) (seenTenure : v.tenure = some tenure) :
    ∃ holder, (epoch, holder) ∈ seals ∧ holder.tenure = tenure := by
  cases s with
  | absent => simp [Spec.permits] at h
  | live l =>
    simp only [Spec.permits, Bool.and_eq_true, seenEpoch, seenTenure] at h
    obtain ⟨⟨⟨⟨_, _⟩, _⟩, named⟩, _⟩ := h
    obtain ⟨⟨e, holder⟩, member, proof⟩ := List.any_eq_true.mp named
    obtain ⟨rfl, ht⟩ := of_decide_eq_true proof
    exact ⟨holder, member, ht⟩

theorem custody_cannot_write {limits s session op value next}
    (custody : session.holder.tenure = .custody)
    (ordinary : ∀ epoch guard, op ≠ .seal epoch guard) :
    ¬ Success limits s session op value next := by
  intro success
  have noWrite : session.mayWrite = false := by simp [Session.mayWrite, custody]
  have allowed : session.mayWrite = true := by
    cases op with
    | «seal» epoch guard => exact False.elim (ordinary epoch guard rfl)
    | create id => exact (create_success success).2.2.1
    | append epoch position records =>
      obtain ⟨_, _, _, first⟩ := append_first success
      exact (put_facts first).authorized
    | trim epoch through =>
      cases s with
      | absent => simp [Success, Spec.decide] at success
      | live live => exact (trim_success success).2.2.1
    | endStream epoch size =>
      cases s with
      | absent => simp [Success, Spec.decide] at success
      | live live => exact (end_success success).2.2.1
  exact Bool.noConfusion (noWrite.symm.trans allowed)

end Logkeeper.Contract
