import Logkeeper.Feed.OwnerCertification

namespace Logkeeper.Feed.OwnerReadiness

open Logkeeper.Feed.OwnerCertification (Watermarks Classified complete complete_is_min_over_members
  missing_member_is_busy)

/-! LKVIEW-READY: view-certified readiness and owner hand-off.

A projection of
* the current-view branch of `OwnerJournals::page` with `OwnerStream::complete_view`
  (`keeper/src/store/owner/incoming.rs`, `keeper/src/advances/owner.rs`), and
  the `Watermark`, `Replicate` and `Relay` admission of `OwnerJournals::receive`
  with `OwnerStream::watermark` and `Views::get`
  (`keeper/src/store/owner/views.rs`), as driven by `handoff_lane`
  (`server/src/forwarding.rs`);
* `Checkpoints::{at,replicate,record_floor}`
  (`keeper/src/advances/owner/checkpoints.rs`);
* the gap branch of `OwnerStream::begin_backfill`, `OwnerStream::ingest` and the
  local floor check of `OwnerStream::read_page`.

The per-view watermark index and its certificate are those of
`Feed/OwnerCertification.lean`: a certified time is the minimum over exactly
the bound member identities, and a member without a ranked watermark keeps
the view Busy. Their preservation through owner snapshot and tail replay is
checked by the Rust tests named in the commit. -/

/-! ## Current reads -/

/-- Admission of a `Watermark` mutation: `Views::get(stream, view, now, old =
false)` accepts only the applied epoch, the source must be an authenticated
member of it, and `OwnerStream::watermark` requires a ready source whose
delivered prefix ends at the watermark. -/
def admitWatermark (current view : Nat) (member ready : Bool) (through high : Nat) : Bool :=
  decide (view = current) && member && ready && decide (through = high)

theorem and_true {a b : Bool} (h : (a && b) = true) : a = true ∧ b = true := by
  cases a with
  | false => cases h
  | true => exact ⟨rfl, h⟩

/-- A watermark counts for a view only when it was delivered under that
applied view by one of its members after that member's backfill finished. -/
theorem admitted_watermark {current view through high : Nat} {member ready : Bool}
    (h : admitWatermark current view member ready through high = true) :
    view = current ∧ member = true ∧ ready = true ∧ through = high := by
  have parts : (((decide (view = current) && member) && ready) && decide (through = high)) = true := h
  obtain ⟨abc, d⟩ := and_true parts
  obtain ⟨ab, c⟩ := and_true abc
  obtain ⟨a, b⟩ := and_true ab
  exact ⟨of_decide_eq_true a, b, c, of_decide_eq_true d⟩

inductive Read where
  | busy
  | page (completeThrough : Int)
  deriving DecidableEq, Repr

/-- The current-view branch of `page`: `complete_view` or Busy, which the
reply maps to `Unavailable` without a page or cursor. -/
def readCurrent (w : Watermarks) : Read :=
  match complete w with
  | some t => .page t
  | none => .busy

theorem readCurrent_page {w : Watermarks} {t : Int} (h : readCurrent w = .page t) : complete w = some t := by
  unfold readCurrent at h
  cases hc : complete w with
  | none =>
    rw [hc] at h
    cases h
  | some t' =>
    rw [hc] at h
    cases h
    rfl

/-- A current page's complete-through time is the minimum over exactly the
members of the requested view. -/
theorem current_page_is_member_minimum {w : Watermarks} {t : Int} (cls : Classified w)
    (unique : (w.matched.map Prod.snd).Nodup) (h : readCurrent w = .page t) :
    ∃ b, w.members = some b ∧ (∀ s ∈ b.members, ∃ mark ∈ w.matched, mark.2 = s ∧ t ≤ mark.1) ∧
      ∃ mark ∈ w.matched, mark.1 = t ∧ mark.2 ∈ b.members :=
  complete_is_min_over_members cls unique (readCurrent_page h)

/-- A member with no certified watermark, for example one still in partial
backfill (`OwnerStream::watermark` refuses a source that is not ready),
keeps the view Busy. -/
theorem partial_backfill_is_busy {w : Watermarks} {b : Logkeeper.Feed.OwnerCertification.Bound}
    (cls : Classified w) (unique : (w.matched.map Prod.snd).Nodup) (bound : w.members = some b)
    {s : Logkeeper.Feed.OwnerCertification.Source} (member : s ∈ b.members)
    (missing : ∀ mark ∈ w.matched, mark.2 ≠ s) : readCurrent w = .busy := by
  cases hc : readCurrent w with
  | busy => rfl
  | page t =>
    exact absurd ((readCurrent_page hc).symm.trans (missing_member_is_busy cls unique bound member missing))
      (fun e => by cases e)

/-! ## Owner hand-off -/

/-- `Views::get` reduced to availability: the applied epoch, or an older
epoch still inside its grace when `old` is requested. `owners e` is the
ranking that epoch's view stored. -/
structure ViewsAt where
  current : Nat
  recent : Nat → Bool
  owners : Nat → List Nat

def available (v : ViewsAt) (epoch : Nat) (old : Bool) : Bool :=
  decide (epoch = v.current) || (old && v.recent epoch)

/-- `Relay` admission: the stream must be available at the current epoch
with this keeper ranked, and the peer must be ranked for an earlier epoch
still available as an old view. -/
def relayAllowed (v : ViewsAt) (view predecessor peer self : Nat) : Bool :=
  available v view false && decide (predecessor < view) && available v predecessor true &&
    decide (peer ∈ v.owners predecessor) && decide (self ∈ v.owners view)

/-- `Replicate` admission: the peer is a ranked owner of the current view. -/
def replicateAllowed (v : ViewsAt) (view peer self : Nat) : Bool :=
  available v view false && decide (peer ∈ v.owners view) && decide (self ∈ v.owners view)

theorem current_only {v : ViewsAt} {epoch : Nat} (h : available v epoch false = true) : epoch = v.current := by
  have h' : (decide (epoch = v.current) || (false && v.recent epoch)) = true := h
  cases hd : decide (epoch = v.current) with
  | true => exact of_decide_eq_true hd
  | false =>
    rw [hd] at h'
    cases h'

/-- Only a previous ranked owner relays checkpoint history, and only to a
ranked owner of the current view. -/
theorem relay_from_previous_owner {v : ViewsAt} {view predecessor peer self : Nat}
    (h : relayAllowed v view predecessor peer self = true) :
    view = v.current ∧ predecessor < view ∧ peer ∈ v.owners predecessor ∧ self ∈ v.owners view := by
  have parts : ((((available v view false && decide (predecessor < view)) && available v predecessor true) &&
      decide (peer ∈ v.owners predecessor)) && decide (self ∈ v.owners view)) = true := h
  obtain ⟨abcd, e⟩ := and_true parts
  obtain ⟨abc, d⟩ := and_true abcd
  obtain ⟨ab, _⟩ := and_true abc
  obtain ⟨a, b⟩ := and_true ab
  exact ⟨current_only a, of_decide_eq_true b, of_decide_eq_true d, of_decide_eq_true e⟩

theorem replicate_from_current_owner {v : ViewsAt} {view peer self : Nat}
    (h : replicateAllowed v view peer self = true) :
    view = v.current ∧ peer ∈ v.owners view ∧ self ∈ v.owners view := by
  have parts : ((available v view false && decide (peer ∈ v.owners view)) && decide (self ∈ v.owners view)) = true := h
  obtain ⟨ab, c⟩ := and_true parts
  obtain ⟨a, b⟩ := and_true ab
  exact ⟨current_only a, of_decide_eq_true b, of_decide_eq_true c⟩

/-! ## Checkpoint retention evidence -/

/-- One issuer's checkpoint history at a replica: retained link positions,
its full bases in ascending order, and its explicit retirement floor. -/
structure History where
  links : List Nat
  bases : List Nat
  retiredBefore : Option Nat
  deriving DecidableEq, Repr

inductive At where
  | busy
  | expired
  | vector
  deriving DecidableEq, Repr

def below (seq : Nat) (floor : Option Nat) : Bool := (floor.map fun f => decide (seq < f)).getD false

/-- `Checkpoints::at`. -/
def lookupAt (h : Option History) (seq : Nat) : At :=
  match h with
  | none => .busy
  | some hist =>
    if hist.links = [] then .busy
    else if hist.links.any (fun l => decide (l ≤ seq)) = true then .vector
    else if below seq hist.retiredBefore = true then .expired
    else .busy

/-- `Checkpoints::replicate` of a full checkpoint at `seq`: refused below
the explicit floor; otherwise a link and a base, with the floor unchanged. -/
def replicateFull (h : Option History) (seq : Nat) : Option History :=
  match h with
  | none => some ⟨[seq], [seq], none⟩
  | some hist =>
    if below seq hist.retiredBefore = true then none
    else some { hist with links := seq :: hist.links, bases := seq :: hist.bases }

/-- `Checkpoints::record_floor`: an explicit floor must be the first full
base and must raise any earlier floor. -/
def recordFloor (hist : History) (floor : Nat) : Option History :=
  if hist.bases.head? = some floor ∧ (hist.retiredBefore.map fun p => decide (floor ≤ p)).getD false = false
  then some { hist with retiredBefore := some floor } else none

theorem below_some {seq : Nat} {floor : Option Nat} (h : below seq floor = true) : ∃ f, floor = some f ∧ seq < f := by
  cases floor with
  | none => cases h
  | some f => exact ⟨f, rfl, of_decide_eq_true h⟩

theorem any_false {l : List Nat} {p : Nat → Bool} (h : ¬ l.any p = true) : ∀ x ∈ l, p x = false := by
  intro x m
  cases hx : p x with
  | false => rfl
  | true => exact absurd (List.any_eq_true.mpr ⟨x, m, hx⟩) h

/-- A cursor expires only against an explicit retirement floor above it,
with no retained link at or below it. -/
theorem expired_needs_floor {h : Option History} {seq : Nat} (e : lookupAt h seq = .expired) :
    ∃ hist f, h = some hist ∧ hist.retiredBefore = some f ∧ seq < f ∧ ∀ l ∈ hist.links, seq < l := by
  cases h with
  | none => cases e
  | some hist =>
    have step : lookupAt (some hist) seq =
        if hist.links = [] then .busy
        else if hist.links.any (fun l => decide (l ≤ seq)) = true then .vector
        else if below seq hist.retiredBefore = true then .expired
        else .busy := rfl
    rw [step] at e
    by_cases empty : hist.links = []
    · rw [if_pos empty] at e
      cases e
    · rw [if_neg empty] at e
      by_cases some_le : hist.links.any (fun l => decide (l ≤ seq)) = true
      · rw [if_pos some_le] at e
        cases e
      · rw [if_neg some_le] at e
        by_cases under : below seq hist.retiredBefore = true
        · obtain ⟨f, hf, lt⟩ := below_some under
          refine ⟨hist, f, rfl, hf, lt, fun l m => ?_⟩
          have nle : decide (l ≤ seq) = false := any_false some_le l m
          exact Nat.not_le.mp (of_decide_eq_false nle)
        · rw [if_neg under] at e
          cases e

/-- The first later full checkpoint received at a replica is not a
retention proof: an earlier cursor stays Busy. -/
theorem first_later_checkpoint_is_not_retention {later earlier : Nat} (lt : earlier < later) :
    replicateFull none later = some ⟨[later], [later], none⟩ ∧
      lookupAt (some ⟨[later], [later], none⟩) earlier = .busy := by
  refine ⟨rfl, ?_⟩
  have notEmpty : ¬ ([later] : List Nat) = [] := fun e => by cases e
  have none_le : ¬ ([later] : List Nat).any (fun l => decide (l ≤ earlier)) = true := fun h => by
    obtain ⟨l, m, le⟩ := List.any_eq_true.mp h
    rcases List.mem_cons.mp m with same | inner
    · rw [same] at le
      exact absurd (of_decide_eq_true le) (Nat.not_le.mpr lt)
    · cases inner
  have notBelow : ¬ below earlier (none : Option Nat) = true := fun h => by cases h
  show (if ([later] : List Nat) = [] then At.busy
    else if ([later] : List Nat).any (fun l => decide (l ≤ earlier)) = true then At.vector
    else if below earlier (none : Option Nat) = true then At.expired else At.busy) = At.busy
  rw [if_neg notEmpty, if_neg none_le, if_neg notBelow]

/-- Replication never sets or lowers the explicit floor. -/
theorem replicate_keeps_floor {hist hist' : History} {seq : Nat}
    (h : replicateFull (some hist) seq = some hist') : hist'.retiredBefore = hist.retiredBefore := by
  have step : replicateFull (some hist) seq =
      if below seq hist.retiredBefore = true then none
      else some { hist with links := seq :: hist.links, bases := seq :: hist.bases } := rfl
  rw [step] at h
  by_cases under : below seq hist.retiredBefore = true
  · rw [if_pos under] at h
    cases h
  · rw [if_neg under] at h
    have e : { hist with links := seq :: hist.links, bases := seq :: hist.bases } = hist' := Option.some.inj h
    subst e
    rfl

/-- An explicit floor is the issuer's first retained full base and strictly
raises any earlier floor. -/
theorem record_floor_is_first_base {hist hist' : History} {floor : Nat} (h : recordFloor hist floor = some hist') :
    hist'.retiredBefore = some floor ∧ hist.bases.head? = some floor ∧
      ∀ p, hist.retiredBefore = some p → p < floor := by
  unfold recordFloor at h
  by_cases ok : hist.bases.head? = some floor ∧ (hist.retiredBefore.map fun p => decide (floor ≤ p)).getD false = false
  · rw [if_pos ok] at h
    have e : { hist with retiredBefore := some floor } = hist' := Option.some.inj h
    refine ⟨by subst e; rfl, ok.1, fun p hp => ?_⟩
    have raised := ok.2
    rw [hp] at raised
    exact Nat.not_le.mp (of_decide_eq_false raised)
  · rw [if_neg ok] at h
    cases h

/-! ## Source retention gaps -/

/-- One source's state in an owner journal: the journal's last position,
its retirement floor, the source's delivered high (if known) and whether its
predecessor marker is recorded. -/
structure OwnerSrc where
  high : Nat
  floor : Nat
  src : Option Nat
  marked : Bool
  deriving DecidableEq, Repr

/-- The registration step of `begin_backfill` for a retained prefix starting
at `floor`. A known source behind its delivered high keeps its state; a
source whose prefix was lost records the gap at a fresh owner position that
becomes the owner floor. -/
def gapStep (o : OwnerSrc) (floor : Nat) (known : Bool) (h : Nat) : Option OwnerSrc :=
  if known = true ∧ floor ≤ h then some o
  else if known = true ∧ o.marked = true then none
  else if known = false ∧ floor = 0 then some { o with src := some 0 }
  else some ⟨o.high + 1, o.high + 1, some floor, o.marked⟩

def beginBackfill (o : OwnerSrc) (floor through : Nat) : Option OwnerSrc :=
  if through < floor then none else gapStep o floor o.src.isSome (o.src.getD 0)

/-- `ingest` of the next source sequence: a new owner position. -/
def ingest (o : OwnerSrc) (srcSeq : Nat) : Option (OwnerSrc × Nat) :=
  if o.src.isSome = true ∧ o.src.getD 0 + 1 = srcSeq then
    some ({ o with high := o.high + 1, src := some srcSeq }, o.high + 1)
  else none

/-- The local floor check of `read_page`: a page is served only from a
cursor at or above the owner floor; below it the cursor expires. -/
def serves (o : OwnerSrc) (cursor : Nat) : Bool := decide (o.floor ≤ cursor)

/-- A lost source prefix advances the explicit owner floor to a fresh gap
position before any suffix entry is accepted, and the suffix resumes right
after the retained floor. -/
theorem gap_sets_floor {o o' : OwnerSrc} {h floor through : Nat} (known : o.src = some h)
    (lost : h < floor) (b : beginBackfill o floor through = some o') :
    o'.floor = o.high + 1 ∧ o'.high = o.high + 1 ∧ o'.src = some floor := by
  unfold beginBackfill at b
  by_cases bad : through < floor
  · rw [if_pos bad] at b
    cases b
  · rw [if_neg bad] at b
    have hsome : o.src.isSome = true := by
      rewrite [known]
      rfl
    have hget : o.src.getD 0 = h := by
      rewrite [known]
      rfl
    rw [hsome, hget] at b
    unfold gapStep at b
    have c1 : ¬ (true = true ∧ floor ≤ h) := fun c => Nat.not_le.mpr lost c.2
    rw [if_neg c1] at b
    by_cases mk : true = true ∧ o.marked = true
    · rw [if_pos mk] at b
      cases b
    · rw [if_neg mk] at b
      have c3 : ¬ (true = false ∧ floor = 0) := fun c => by cases c.1
      rw [if_neg c3] at b
      have e : (⟨o.high + 1, o.high + 1, some floor, o.marked⟩ : OwnerSrc) = o' := Option.some.inj b
      rw [← e]
      exact ⟨rfl, rfl, rfl⟩

/-- Every suffix entry lands strictly above the owner floor, and accepting
it keeps the floor. -/
theorem suffix_above_floor {o o' : OwnerSrc} {srcSeq p : Nat} (inv : o.floor ≤ o.high)
    (h : ingest o srcSeq = some (o', p)) : o.floor < p ∧ o'.floor = o.floor ∧ o'.floor ≤ o'.high := by
  unfold ingest at h
  by_cases nextSeq : o.src.isSome = true ∧ o.src.getD 0 + 1 = srcSeq
  · rw [if_pos nextSeq] at h
    obtain ⟨eo, ep⟩ := Prod.mk.inj (Option.some.inj h)
    subst eo
    subst ep
    exact ⟨Nat.lt_succ_of_le inv, rfl, Nat.le_succ_of_le inv⟩
  · rw [if_neg nextSeq] at h
    cases h

/-- No owner page is returned to a cursor behind a known gap. -/
theorem no_page_across_gap {o : OwnerSrc} {cursor : Nat} (behind : cursor < o.floor) : serves o cursor = false :=
  decide_eq_false (Nat.not_le.mpr behind)

/-! ## Mutation controls -/

section Controls

/-- Count a watermark from the wrong view: accept any epoch. -/
def admitAnyView (_ _ : Nat) (member ready : Bool) (through high : Nat) : Bool :=
  member && ready && decide (through = high)

/-- Take the maximum time over the ranked watermarks. -/
def maxTime : List Int → Option Int
  | [] => none
  | t :: rest => some ((maxTime rest).elim t fun m => if t ≤ m then m else t)

/-- Let a non-owner relay history. -/
def relayAnyone (v : ViewsAt) (view predecessor _ self : Nat) : Bool :=
  available v view false && decide (predecessor < view) && decide (self ∈ v.owners view)

/-- Treat the first later full checkpoint as expired. -/
def lookupEager (h : Option History) (seq : Nat) : At :=
  match h with
  | none => .busy
  | some hist => if hist.links.any (fun l => decide (l ≤ seq)) = true then .vector else .expired

/-- Return an owner page across a known source gap. -/
def servesAll (_ : OwnerSrc) (_ : Nat) : Bool := true

def views0 : ViewsAt := ⟨5, fun e => decide (e = 4), fun e => if e = 4 then [1, 2] else [2, 3]⟩

theorem control_ready :
    -- a watermark delivered under epoch 4 counts for epoch 5
    (admitAnyView 5 4 true true 7 7 = true ∧ admitWatermark 5 4 true true 7 7 = false) ∧
    -- the maximum is not the members' minimum
    (maxTime [3, 9] = some 9 ∧ Logkeeper.Feed.OwnerCertification.minTime [(3, ⟨1, 1, 1⟩), (9, ⟨2, 1, 1⟩)] = some 3) ∧
    -- keeper 9, never ranked, relays history
    (relayAnyone views0 5 4 9 3 = true ∧ relayAllowed views0 5 4 9 3 = false ∧ relayAllowed views0 5 4 1 3 = true) ∧
    -- a later full checkpoint expires an earlier cursor
    (lookupEager (some ⟨[8], [8], none⟩) 3 = .expired ∧ lookupAt (some ⟨[8], [8], none⟩) 3 = .busy) ∧
    -- a cursor behind the gap is served
    (servesAll ⟨5, 5, some 9, false⟩ 2 = true ∧ serves ⟨5, 5, some 9, false⟩ 2 = false) := by
  decide

end Controls

end Logkeeper.Feed.OwnerReadiness
