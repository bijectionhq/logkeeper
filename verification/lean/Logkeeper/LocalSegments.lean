import Std

namespace Logkeeper.LocalSegments

abbrev SegmentId := Nat
abbrev Db := Nat
abbrev Lsn := Nat
abbrev Writer := Nat

def maxFencedEnds : Nat := 4096

inductive Entry where
  | writing (writer : Option Writer)
  | fenced (endAt : Lsn)
  | orphan (db : Db) (base : Lsn)
  deriving DecidableEq

/-- The map represents the local mutex's entries. The queue holds only keys
for fenced entries, oldest first. A writer field is the result of upgrading
the weak reference at the point where it is read. -/
structure Local where
  entries : SegmentId → Option Entry
  fifo : List SegmentId

def empty : Local := ⟨fun _ => none, []⟩

def Indexed (s : Local) : Prop :=
  ∀ seg, seg ∈ s.fifo ↔ ∃ e, s.entries seg = some (.fenced e)

def Valid (cap : Nat) (s : Local) : Prop :=
  s.fifo.length ≤ cap ∧ s.fifo.Nodup ∧ Indexed s

theorem empty_valid (cap : Nat) : Valid cap empty := by
  simp [Valid, Indexed, empty]

private def put (s : Local) (seg : SegmentId) (entry : Option Entry) : Local :=
  { s with entries := fun i => if i = seg then entry else s.entries i }

/-- Remove a slot and its queue key. Filtering a key outside the queue has
no effect when an install replaces a non-fenced entry. -/
def forget (s : Local) (seg : SegmentId) : Local :=
  { put s seg none with fifo := s.fifo.filter (fun i => decide (i ≠ seg)) }

theorem forget_valid {cap : Nat} {s : Local} (ok : Valid cap s) (seg : SegmentId) :
    Valid cap (forget s seg) := by
  refine ⟨Nat.le_trans (List.length_filter_le _ _) ok.1, List.Pairwise.filter _ ok.2.1, ?_⟩
  intro i
  by_cases same : i = seg
  · simp [forget, put, same]
  · simpa [forget, put, same] using ok.2.2 i

private theorem forgotten_slot_is_clear (s : Local) (seg : SegmentId) :
    (forget s seg).entries seg = none ∧ seg ∉ (forget s seg).fifo := by
  simp [forget, put]

def forgetEnd (s : Local) (seg : SegmentId) : Local :=
  match s.entries seg with
  | some (.fenced _) => forget s seg
  | _ => s

theorem successful_drop_forgets {s : Local} {seg : SegmentId} {e : Lsn}
    (fenced : s.entries seg = some (.fenced e)) :
    (forgetEnd s seg).entries seg = none ∧ seg ∉ (forgetEnd s seg).fifo := by
  simpa [forgetEnd, fenced] using forgotten_slot_is_clear s seg

theorem forget_end_valid {cap : Nat} {s : Local} (ok : Valid cap s) (seg : SegmentId) :
    Valid cap (forgetEnd s seg) := by
  cases entry : s.entries seg with
  | none => simpa [forgetEnd, entry] using ok
  | some entry' =>
    cases entry' with
    | fenced e => simpa [forgetEnd, entry] using forget_valid ok seg
    | writing w => simpa [forgetEnd, entry] using ok
    | orphan db base => simpa [forgetEnd, entry] using ok

private theorem outside_fifo {s : Local} (index : Indexed s) {seg : SegmentId}
    (notFenced : ∀ e, s.entries seg ≠ some (.fenced e)) : seg ∉ s.fifo := by
  intro member
  obtain ⟨e, existing⟩ := (index _).mp member
  exact notFenced e existing

private theorem put_nonfence_valid {cap : Nat} {s : Local} (ok : Valid cap s)
    {seg : SegmentId} (outside : seg ∉ s.fifo) {entry : Option Entry}
    (notFenced : ∀ e, entry ≠ some (.fenced e)) : Valid cap (put s seg entry) := by
  refine ⟨ok.1, ok.2.1, ?_⟩
  intro i
  by_cases same : i = seg
  · subst i
    simp [put, outside, notFenced]
  · simpa [put, same] using ok.2.2 i

def install (s : Local) (seg : SegmentId) (writer : Writer) : Bool × Local :=
  if s.entries seg = none then (true, put s seg (some (.writing (some writer)))) else (false, s)

theorem install_valid {cap : Nat} {s : Local} (ok : Valid cap s) (seg : SegmentId)
    (writer : Writer) : Valid cap (install s seg writer).2 := by
  unfold install
  split
  · rename_i vacant
    have outside := outside_fifo ok.2.2 (seg := seg) (by intro e; simp [vacant])
    exact put_nonfence_valid ok outside (by intro e; simp)
  · exact ok

theorem install_preserves_fence {s : Local} {seg : SegmentId} {e : Lsn}
    (fenced : s.entries seg = some (.fenced e)) (writer : Writer) :
    install s seg writer = (false, s) := by
  simp [install, fenced]

def markOrphan (s : Local) (db : Db) (seg : SegmentId) (base : Lsn) : Local :=
  if s.entries seg = none then put s seg (some (.orphan db base)) else s

theorem mark_orphan_valid {cap : Nat} {s : Local} (ok : Valid cap s) (db : Db)
    (seg : SegmentId) (base : Lsn) : Valid cap (markOrphan s db seg base) := by
  unfold markOrphan
  split
  · rename_i absent
    exact put_nonfence_valid ok (outside_fifo ok.2.2 (by intro e; simp [absent]))
      (by intro e; simp)
  · exact ok

private def evict (s : Local) : Local :=
  match s.fifo with
  | [] => s
  | oldest :: rest => { put s oldest none with fifo := rest }

private theorem evict_full {cap : Nat} {s : Local} (ok : Valid cap s)
    (positive : 0 < cap) (full : s.fifo.length = cap) :
    Valid cap (evict s) ∧ (evict s).fifo.length + 1 = cap := by
  cases queue : s.fifo with
  | nil => simp [queue] at full; omega
  | cons oldest rest =>
    have length : rest.length + 1 = cap := by simpa [queue] using full
    have unique : (oldest :: rest).Nodup := by simpa [queue] using ok.2.1
    have tail := List.nodup_cons.mp unique
    refine ⟨⟨by simpa [evict, queue] using (show rest.length ≤ cap by omega),
      by simpa [evict, queue] using tail.2, ?_⟩, by simpa [evict, queue] using length⟩
    intro i
    by_cases same : i = oldest
    · subst i
      simp [evict, queue, put, tail.1]
    · simpa [evict, queue, put, same] using ok.2.2 i

private theorem evict_keeps_other_states {s : Local} (index : Indexed s)
    {seg : SegmentId} {entry : Entry} (present : s.entries seg = some entry)
    (other : ∀ e, entry ≠ .fenced e) : (evict s).entries seg = some entry := by
  cases queue : s.fifo with
  | nil => simpa [evict, queue] using present
  | cons oldest rest =>
    have different : seg ≠ oldest := by
      intro same
      subst seg
      have member : oldest ∈ s.fifo := by simp [queue]
      obtain ⟨e, fenced⟩ := (index _).mp member
      exact other e (Option.some.inj (present.symm.trans fenced))
    simpa [evict, queue, put, different] using present

private theorem evict_keeps_absent {s : Local} {seg : SegmentId}
    (absent : s.entries seg = none) : (evict s).entries seg = none := by
  cases queue : s.fifo with
  | nil => simpa [evict, queue] using absent
  | cons oldest rest => simp [evict, queue, put, absent]

private def pushEnd (s : Local) (seg : SegmentId) (e : Lsn) : Local :=
  { put s seg (some (.fenced e)) with fifo := s.fifo ++ [seg] }

private theorem pushEnd_valid {cap : Nat} {s : Local} (ok : Valid cap s)
    {seg : SegmentId} (absent : s.entries seg = none) (room : s.fifo.length < cap)
    (e : Lsn) : Valid cap (pushEnd s seg e) := by
  have fresh : seg ∉ s.fifo := by
    intro member
    obtain ⟨_, existing⟩ := (ok.2.2 _).mp member
    rw [absent] at existing
    cases existing
  refine ⟨by simpa [pushEnd] using (show s.fifo.length + 1 ≤ cap by omega), ?_, ?_⟩
  · apply List.nodup_append.mpr
    refine ⟨ok.2.1, by simp, ?_⟩
    intro a ha b hb
    have eq : b = seg := by simpa using hb
    subst b
    exact fun same => fresh (same ▸ ha)
  · intro i
    by_cases same : i = seg
    · simp [pushEnd, put, same]
    · simpa [pushEnd, put, same] using ok.2.2 i

def rememberEnd (cap : Nat) (s : Local) (seg : SegmentId) (e : Lsn) : Local :=
  if s.entries seg = none then
    pushEnd (if s.fifo.length = cap then evict s else s) seg e
  else s

theorem remember_end_valid {cap : Nat} {s : Local} (ok : Valid cap s) (positive : 0 < cap)
    (seg : SegmentId) (e : Lsn) : Valid cap (rememberEnd cap s seg e) := by
  unfold rememberEnd
  split
  · rename_i absent
    split
    · rename_i full
      obtain ⟨valid, length⟩ := evict_full ok positive full
      exact pushEnd_valid valid (evict_keeps_absent absent) (by omega) e
    · rename_i slack
      have bound := ok.1
      exact pushEnd_valid ok absent (by omega) e
  · exact ok

theorem fifo_evicts_oldest {s : Local} {cap : Nat} {oldest fresh : SegmentId} {rest : List SegmentId}
    (queue : s.fifo = oldest :: rest) (full : s.fifo.length = cap)
    (absent : s.entries fresh = none) (freshId : fresh ≠ oldest) (e : Lsn) :
    (rememberEnd cap s fresh e).fifo = rest ++ [fresh] ∧
      (rememberEnd cap s fresh e).entries oldest = none ∧
      (rememberEnd cap s fresh e).entries fresh = some (.fenced e) := by
  rw [rememberEnd, if_pos absent, if_pos full]
  simp [pushEnd, evict, put, queue, Ne.symm freshId]

theorem read_keeps_writer {s : Local} {seg : SegmentId} {writer : Option Writer}
    (writing : s.entries seg = some (.writing writer)) (cap : Nat) (e : Lsn) :
    rememberEnd cap s seg e = s := by
  simp [rememberEnd, writing]

theorem cache_keeps_orphan {s : Local} (index : Indexed s) {seg : SegmentId} {db : Db}
    {base : Lsn} (orphan : s.entries seg = some (.orphan db base))
    (cap : Nat) (learned : SegmentId) (endAt : Lsn) :
    (rememberEnd cap s learned endAt).entries seg = some (.orphan db base) := by
  by_cases same : seg = learned
  · simp [rememberEnd, ← same, orphan]
  · have kept := evict_keeps_other_states index orphan (by intro e; simp)
    by_cases full : s.fifo.length = cap <;>
      by_cases vacant : s.entries learned = none <;>
      simp [rememberEnd, full, vacant, pushEnd, put, same, kept, orphan]

def rememberRetiredEnd (cap : Nat) (s : Local) (current : Option SegmentId)
    (seg : SegmentId) (e : Lsn) : Local :=
  if current = some seg then s else rememberEnd cap s seg e

theorem current_writer_cannot_use_fifo (s : Local) (cap : Nat) (seg : SegmentId) (e : Lsn) :
    rememberRetiredEnd cap s (some seg) seg e = s := by
  simp [rememberRetiredEnd]

theorem remember_retired_end_valid {cap : Nat} {s : Local} (ok : Valid cap s) (positive : 0 < cap)
    (current : Option SegmentId) (seg : SegmentId) (e : Lsn) :
    Valid cap (rememberRetiredEnd cap s current seg e) := by
  unfold rememberRetiredEnd
  split
  · exact ok
  · exact remember_end_valid ok positive seg e

def writer (s : Local) (seg : SegmentId) : Option Writer :=
  match s.entries seg with
  | some (.writing writer) => writer
  | _ => none

def release (s : Local) (seg : SegmentId) (releasable : Bool) : Local :=
  match s.entries seg with
  | some (.writing _) => if releasable then put s seg none else s
  | _ => s

theorem release_valid {cap : Nat} {s : Local} (ok : Valid cap s) (seg : SegmentId)
    (releasable : Bool) : Valid cap (release s seg releasable) := by
  cases current : s.entries seg with
  | none => simpa [release, current] using ok
  | some entry =>
    cases entry with
    | writing w =>
      have outside := outside_fifo ok.2.2 (seg := seg) (by intro e; simp [current])
      cases releasable
      · simpa [release, current] using ok
      · simpa [release, current] using
          (put_nonfence_valid ok outside (entry := none) (by intro e; simp))
    | fenced e => simpa [release, current] using ok
    | orphan db base => simpa [release, current] using ok

theorem release_keeps_fence {s : Local} {seg : SegmentId} {e : Lsn}
    (fenced : s.entries seg = some (.fenced e)) (releasable : Bool) :
    release s seg releasable = s := by
  simp [release, fenced]

/-- After a won hot-head CAS, settle takes a Writing entry and optionally
records the recovered cut. It keeps an end or orphan already in the slot. -/
def settle (cap : Nat) (s : Local) (current : Option SegmentId) (old : SegmentId) (recovered : Option Lsn) :
    Option Writer × Local :=
  if current = some old then (none, s) else
    let cleared := release s old true
    (writer s old, match recovered with
      | none => cleared
      | some e => rememberRetiredEnd cap cleared current old e)

def afterSealCAS (won : Bool) (cap : Nat) (s : Local) (current : Option SegmentId) (old : SegmentId)
    (recovered : Option Lsn) : Option Writer × Local :=
  if won then settle cap s current old recovered else (none, s)

theorem lost_cas_keeps_local (s : Local) (cap : Nat) (current : Option SegmentId)
    (old : SegmentId) (recovered : Option Lsn) :
    afterSealCAS false cap s current old recovered = (none, s) := rfl

theorem settle_valid {cap : Nat} {s : Local} (ok : Valid cap s) (positive : 0 < cap)
    (current : Option SegmentId) (old : SegmentId) (recovered : Option Lsn) :
    Valid cap (settle cap s current old recovered).2 := by
  unfold settle
  split
  · exact ok
  · cases recovered with
    | none => exact release_valid ok old true
    | some e => exact remember_retired_end_valid (release_valid ok old true) positive current old e

theorem settle_takes_writer_and_records_recovered_end {s : Local} (cap : Nat)
    {current : Option SegmentId} {old : SegmentId} {core : Option Writer} (e : Lsn)
    (retired : current ≠ some old) (writing : s.entries old = some (.writing core)) :
    (settle cap s current old (some e)).1 = core ∧
      (settle cap s current old (some e)).2.entries old = some (.fenced e) := by
  simp [settle, retired, writer, writing, release, rememberRetiredEnd, rememberEnd, pushEnd, put]

/-- The call sites supply the certificate check or a terminal head observation.
An ordinary keeper state report has no path to the fence cache. -/
inductive ReadEvidence where
  | predecessor (certificateOk : Bool) (endAt : Lsn)
  | terminalHead (endAt : Lsn)
  | keeperReport (endAt : Lsn)

def learnEnd (cap : Nat) (s : Local) (current : Option SegmentId)
    (seg : SegmentId) (source : ReadEvidence) : Local :=
  match source with
  | .predecessor true e | .terminalHead e => rememberRetiredEnd cap s current seg e
  | _ => s

theorem learn_end_valid {cap : Nat} {s : Local} (ok : Valid cap s) (positive : 0 < cap)
    (current : Option SegmentId) (seg : SegmentId) (source : ReadEvidence) :
    Valid cap (learnEnd cap s current seg source) := by
  cases source with
  | predecessor certificateOk endAt =>
    cases certificateOk
    · exact ok
    · exact remember_retired_end_valid ok positive current seg endAt
  | terminalHead endAt => exact remember_retired_end_valid ok positive current seg endAt
  | keeperReport _ => exact ok

theorem production_fifo_bounded {s : Local} (ok : Valid maxFencedEnds s)
    (current : Option SegmentId) (seg : SegmentId) (source : ReadEvidence) :
    (learnEnd maxFencedEnds s current seg source).fifo.length ≤ maxFencedEnds :=
  (learn_end_valid ok (by decide) current seg source).1

theorem uncertified_read_keeps_cache (s : Local) (cap : Nat) (current : Option SegmentId)
    (seg : SegmentId) (e : Lsn) :
    learnEnd cap s current seg (.predecessor false e) = s ∧
      learnEnd cap s current seg (.keeperReport e) = s :=
  ⟨rfl, rfl⟩

def recordedEnd (s : Local) (seg : SegmentId) (findInHeadAndLineage : SegmentId → Option Lsn) :
    Option Lsn :=
  match s.entries seg with
  | some (.fenced e) => some e
  | _ => findInHeadAndLineage seg

theorem evicted_end_uses_head_walk {s : Local} {seg : SegmentId}
    (missing : s.entries seg = none) (walk : SegmentId → Option Lsn) :
    recordedEnd s seg walk = walk seg := by
  simp [recordedEnd, missing]

def orphanBase (s : Local) (db : Db) (seg : SegmentId) : Option Lsn :=
  match s.entries seg with
  | some (.orphan owner base) => if owner = db then some base else none
  | _ => none

/-- The version, lineage and walk-floor checks are the existing W3 listing
predicate. The local base check uses the slot as observed under the mutex
before the asynchronous delete. -/
def planOrphanDelete (s : Local) (db : Db) (listed : Db → List SegmentId)
    (seg : SegmentId) (eligible : Bool) (installedBase : Lsn) : Prop :=
  seg ∈ listed db ∧ eligible = true ∧
    ∀ base, orphanBase s db seg = some base → base ≤ installedBase

theorem collection_respects_list_and_base {s : Local} {db : Db} {listed : Db → List SegmentId}
    {seg : SegmentId} {eligible : Bool} {installedBase : Lsn}
    (planned : planOrphanDelete s db listed seg eligible installedBase) :
    seg ∈ listed db ∧ (∀ base, orphanBase s db seg = some base → base ≤ installedBase) :=
  ⟨planned.1, planned.2.2⟩

def finishCollection (s : Local) (db : Db) (seg : SegmentId) (named deleted : Bool) : Local :=
  if (named || deleted) && (orphanBase s db seg).isSome then put s seg none else s

theorem finish_collection_valid {cap : Nat} {s : Local} (ok : Valid cap s)
    (db : Db) (seg : SegmentId) (named deleted : Bool) :
    Valid cap (finishCollection s db seg named deleted) := by
  unfold finishCollection
  split
  · rename_i clearing
    have outside := outside_fifo ok.2.2 (seg := seg) (by
      intro e fenced
      simp [orphanBase, fenced] at clearing)
    exact put_nonfence_valid ok outside (by intro e; simp)
  · exact ok

theorem failed_collection_keeps_guard (s : Local) (db : Db) (seg : SegmentId) :
    finishCollection s db seg false false = s := rfl

theorem concurrent_failures_keep_guard (s : Local) (db otherDb : Db) (seg other : SegmentId) :
    orphanBase
      (finishCollection (finishCollection s db seg false false) otherDb other false false) db seg =
    orphanBase s db seg := rfl

theorem other_collection_keeps_guard {s : Local} {db otherDb : Db} {seg other : SegmentId}
    {base : Lsn} (orphan : s.entries seg = some (.orphan db base))
    (independent : seg ≠ other ∨ db ≠ otherDb) (named deleted : Bool) :
    orphanBase (finishCollection s otherDb other named deleted) db seg = some base := by
  rcases independent with different | different
  · unfold finishCollection
    split <;> simp [orphanBase, put, different, orphan]
  · by_cases same : seg = other
    · subst other
      simp [finishCollection, orphanBase, orphan, different]
    · unfold finishCollection
      split <;> simp [orphanBase, put, same, orphan]

/-- The cap-one instances exercise the three mutations at the operation that
would lose the state. The Rust regression uses the production cap. -/
theorem local_state_controls :
    let writing := (install empty 1 4).2
    let settled := (settle 1 writing none 1 (some 6)).2
    let orphan := markOrphan empty 2 3 8
    (rememberRetiredEnd 1 writing none 1 6).entries 1 = some (.writing (some 4)) ∧
      (release settled 1 true).entries 1 = some (.fenced 6) ∧
      orphanBase (rememberRetiredEnd 1 (rememberRetiredEnd 1 orphan none 1 6) none 2 7) 2 3 = some 8 ∧
      (rememberRetiredEnd 1 (rememberRetiredEnd 1 orphan none 1 6) none 2 7).entries 1 = none := by
  decide

end Logkeeper.LocalSegments
