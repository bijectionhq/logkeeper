import Logkeeper.Feed.ReopenFence

namespace Logkeeper.Feed.ApplyFence

/-! LKVIEW-APPLY-FENCE: apply a view only after fencing a departed source.

Builds on the lease-slot projection of `Feed/ReopenFence.lean`. Adds the
per-source WAL route lock of `SourceRoutes::{synchronize,with_bounds}` in
`keeper/src/store/source_routes.rs`, the observer that `ViewFollower::
{refresh_observing,propose_observing}` in `proto/src/directory/view_chain.rs` runs
before installing a verified prefix (`fence_departed` in
`server/src/membership.rs`), and the join/remove check of
`ViewSnapshot::apply` in `proto/src/directory/view.rs`.

Every numbering commit (an entry, a retention gap or a split marker) checks
the lease and publishes its source head while holding the route lock, and
`SegmentStore::fence_source_lease` revokes under the same lock. The lock
therefore serializes them: an `Event` list is that serial order. -/

open Logkeeper.Feed.ReopenFence

inductive Event where
  /-- A lease operation; a revocation runs under the route lock. -/
  | lease (op : Op)
  /-- One numbering commit by the named incarnation: check, then publish. -/
  | assign (s : Source)

def advance (slot : Slot) : Event → Slot
  | .lease op => step slot op
  | .assign _ => slot

/-- The commit succeeds exactly when the check sees the incarnation's own
active lease. -/
def commitsNow (slot : Slot) (s : Source) : Event → Bool
  | .assign t => decide (t = s) && decide (authority slot.state = some s)
  | .lease _ => false

/-- Whether `s` commits anywhere in the serialized events. -/
def commitsAny (s : Source) : Slot → List Event → Bool
  | _, [] => false
  | slot, e :: rest => commitsNow slot s e || commitsAny s (advance slot e) rest

theorem commitsAny_cons (s : Source) (slot : Slot) (e : Event) (rest : List Event) :
    commitsAny s slot (e :: rest) = (commitsNow slot s e || commitsAny s (advance slot e) rest) := rfl

/-- Installs in this store carry its keeper (`install_source_lease`). -/
def Keyed (keeper : Nat) : Event → Prop
  | .lease (.install k _ _ _) => k = keeper
  | _ => True

/-- After `s` is revoked, the slot holds an incarnation of the same keeper
at or above `s`, and at `s`'s own incarnation it is revoked or poisoned. -/
inductive Fenced (s : Source) : Option Numbering → Prop where
  | mk (src : Source) (perm : Permission) :
      src.1 = s.1 → s.2 ≤ src.2 → (src.2 = s.2 → perm = .revoked ∨ perm = .failed) →
      Fenced s (some ⟨src, perm⟩)

theorem fenced_no_authority {s : Source} {st : Option Numbering} (fenced : Fenced s st) :
    authority st ≠ some s := by
  cases fenced with
  | mk src perm keeper above ended =>
    cases perm with
    | active a =>
      intro held
      have e : src = s := Option.some.inj held
      rcases ended (congrArg Prod.snd e) with bad | bad <;> cases bad
    | recovered => intro held; cases held
    | observed => intro held; cases held
    | revoked => intro held; cases held
    | failed => intro held; cases held

theorem revoked_is_fenced {disk : Option Source} {s : Source} {perm : Permission} :
    Fenced s (revoke ⟨disk, some ⟨s, perm⟩⟩ s).state := by
  rewrite [revoke_some]
  by_cases hit : s = s ∧ perm ≠ .failed
  · rewrite [if_pos hit]
    exact .mk s .revoked rfl (Nat.le_refl _) (fun _ => Or.inl rfl)
  · rewrite [if_neg hit]
    have poisoned : perm = .failed := Decidable.byContradiction (fun ne => hit ⟨rfl, ne⟩)
    rewrite [poisoned]
    exact .mk s .failed rfl (Nat.le_refl _) (fun _ => Or.inr rfl)

theorem fenced_revoke {s t : Source} {disk : Option Source} {st : Option Numbering}
    (fenced : Fenced s st) : Fenced s (revoke ⟨disk, st⟩ t).state := by
  cases fenced with
  | mk src perm keeper above ended =>
    rewrite [revoke_some]
    by_cases hit : src = t ∧ perm ≠ .failed
    · rewrite [if_pos hit, ← hit.1]
      exact .mk src .revoked keeper above (fun _ => Or.inl rfl)
    · rewrite [if_neg hit]
      exact .mk src perm keeper above ended

theorem fenced_observe {s t : Source} {disk : Option Source} {st : Option Numbering}
    (fenced : Fenced s st) : Fenced s (observe ⟨disk, st⟩ t).state := by
  cases fenced with
  | mk src perm keeper above ended =>
    cases perm with
    | recovered =>
      rewrite [observe_recovered]
      by_cases mine : src = t
      · rewrite [if_pos mine, ← mine]
        exact .mk src .observed keeper above
          (fun same => by rcases ended same with bad | bad <;> cases bad)
      · rewrite [if_neg mine]
        exact .mk src .recovered keeper above ended
    | observed => exact .mk src .observed keeper above ended
    | active a => exact .mk src (.active a) keeper above ended
    | revoked => exact .mk src .revoked keeper above ended
    | failed => exact .mk src .failed keeper above ended

/-- No install by this store can give a revoked incarnation authority back:
a renewal of the same incarnation is refused, an older one is refused, and
a different incarnation of the same keeper is strictly newer. -/
theorem fenced_install {s : Source} {disk : Option Source} {st : Option Numbering}
    {keeper generation : Nat} {persistOk : Bool} {l : Lease}
    (fenced : Fenced s st) (keyed : keeper = s.1) :
    Fenced s (storeInstall keeper generation persistOk ⟨disk, st⟩ l).2.state := by
  rewrite [storeInstall_eq]
  by_cases refused : l.member.1 ≠ keeper ∨ l.generation ≠ generation
  · rewrite [if_pos refused]; exact fenced
  · rewrite [if_neg refused]
    have ours : l.member.1 = keeper := Decidable.byContradiction (fun ne => refused (Or.inl ne))
    have sameKeeper : l.member.1 = s.1 := ours.trans keyed
    rewrite [install_eq]
    by_cases off : l.member.2 = 0 ∨ l.assigns = false
    · rewrite [if_pos off]; exact fenced
    · rewrite [if_neg off]
      cases fenced with
      | mk src perm keeper' above ended =>
        show Fenced s (installAt persistOk ⟨disk, some ⟨src, perm⟩⟩ l (some ⟨src, perm⟩)).2.state
        rewrite [installAt_some]
        by_cases broken : perm = .failed
        · rewrite [if_pos broken]; exact .mk src perm keeper' above ended
        · rewrite [if_neg broken]
          by_cases older : l.member.2 < src.2
          · rewrite [if_pos older]; exact .mk src perm keeper' above ended
          · rewrite [if_neg older]
            by_cases mine : src = l.member
            · rewrite [if_pos mine]
              cases perm with
              | observed =>
                show Fenced s (some ⟨l.member, .active l⟩)
                rewrite [← mine]
                exact .mk src (.active l) keeper' above
                  (fun same => by rcases ended same with bad | bad <;> cases bad)
              | active a =>
                rewrite [renewSame_active]
                by_cases same : a = l
                · rewrite [if_pos same]; exact .mk src (.active a) keeper' above ended
                · rewrite [if_neg same]
                  by_cases stale : l.renewed ≤ a.renewed
                  · rewrite [if_pos stale]; exact .mk src (.active a) keeper' above ended
                  · rewrite [if_neg stale]
                    show Fenced s (some ⟨l.member, .active l⟩)
                    rewrite [← mine]
                    exact .mk src (.active l) keeper' above
                      (fun same => by rcases ended same with bad | bad <;> cases bad)
              | recovered => exact .mk src .recovered keeper' above ended
              | revoked => exact .mk src .revoked keeper' above ended
              | failed => exact .mk src .failed keeper' above ended
            · rewrite [if_neg mine]
              have newer : src.2 < l.member.2 := by
                rcases Nat.lt_or_eq_of_le (Nat.le_of_not_lt older) with lt | eq
                · exact lt
                · have same : src = l.member :=
                    calc src = (src.1, src.2) := rfl
                      _ = (l.member.1, l.member.2) := by rw [keeper', sameKeeper, eq]
                      _ = l.member := rfl
                  exact absurd same mine
              have beyond : ¬ l.member.2 = s.2 := by omega
              cases persistOk with
              | true =>
                rewrite [activate_true]
                exact .mk l.member (.active l) sameKeeper (by omega) (fun same => absurd same beyond)
              | false =>
                rewrite [activate_false]
                exact .mk l.member .failed sameKeeper (by omega) (fun _ => Or.inr rfl)

theorem fenced_advance {s : Source} {slot : Slot} {e : Event} (fenced : Fenced s slot.state)
    (keyed : Keyed s.1 e) : Fenced s (advance slot e).state := by
  cases slot with
  | mk disk st =>
    cases e with
    | assign _ => exact fenced
    | lease op =>
      cases op with
      | install keeper generation persistOk l => exact fenced_install fenced keyed
      | observe t => exact fenced_observe fenced
      | revoke t => exact fenced_revoke fenced

/-- Once fenced, an incarnation commits nothing in any later serialized
events of this store. -/
theorem no_commit_when_fenced {s : Source} : ∀ {events : List Event} {slot : Slot},
    Fenced s slot.state → (∀ e ∈ events, Keyed s.1 e) → commitsAny s slot events = false := by
  intro events
  induction events with
  | nil => intro _ _ _; rfl
  | cons e rest ih =>
    intro slot fenced keyed
    have now : commitsNow slot s e = false := by
      cases e with
      | lease _ => rfl
      | assign t =>
        show (decide (t = s) && decide (authority slot.state = some s)) = false
        rewrite [decide_eq_false (fenced_no_authority fenced), Bool.and_false]
        rfl
    rewrite [commitsAny_cons, now,
      ih (fenced_advance fenced (keyed e (List.mem_cons.mpr (Or.inl rfl))))
        (fun x hx => keyed x (List.mem_cons.mpr (Or.inr hx)))]
    rfl

/-! ## The observer runs before the prefix becomes current -/

theorem refresh_installed (members : List Source) (caughtUp : Bool) (s : Source) (slot : Slot) :
    refresh members caughtUp (some s) slot =
      if s ∈ members then (some s, slot) else (none, revoke slot s) := rfl

/-- A follower turn: the observer runs on the verified prefix, then the
prefix becomes current. `propose_observing` runs the same observer whether
this proposer or a helper publishes. -/
structure Turn where
  current : List Source
  installed : Option Source
  slot : Slot

def applyPrefix (members : List Source) (caughtUp : Bool) (t : Turn) : Turn :=
  ⟨members, (refresh members caughtUp t.installed t.slot).1, (refresh members caughtUp t.installed t.slot).2⟩

/-- Applying a verified prefix that no longer contains the installed
incarnation revokes it before the prefix is current, whatever its lease
says, and the incarnation commits nothing afterwards. The match is by the
full incarnation: a prefix that removed the keeper and rejoined it with a
fresh incarnation still revokes the old one. -/
theorem departed_is_fenced_before_current {members : List Source} {caughtUp : Bool}
    {current : List Source} {disk : Option Source} {s : Source} {perm : Permission}
    {events : List Event} (absent : s ∉ members) (keyed : ∀ e ∈ events, Keyed s.1 e) :
    (applyPrefix members caughtUp ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩).current = members ∧
      (applyPrefix members caughtUp ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩).installed = none ∧
      authority (applyPrefix members caughtUp ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩).slot.state ≠ some s ∧
      commitsAny s (applyPrefix members caughtUp ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩).slot events =
        false := by
  have slotIs : (applyPrefix members caughtUp ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩).slot =
      revoke ⟨disk, some ⟨s, perm⟩⟩ s := by
    show (refresh members caughtUp (some s) ⟨disk, some ⟨s, perm⟩⟩).2 = _
    rewrite [refresh_installed, if_neg absent]
    rfl
  have installedIs : (applyPrefix members caughtUp ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩).installed =
      none := by
    show (refresh members caughtUp (some s) ⟨disk, some ⟨s, perm⟩⟩).1 = none
    rewrite [refresh_installed, if_neg absent]
    rfl
  rewrite [slotIs, installedIs]
  exact ⟨rfl, rfl, fenced_no_authority revoked_is_fenced, no_commit_when_fenced revoked_is_fenced keyed⟩

/-- An overlapping assignment either commits before the removal applies or
fails: in the serial order `before ++ [revoke] ++ after`, no commit of the
revoked incarnation lies in `after`. -/
theorem overlap_commits_before_or_fails {disk : Option Source} {s : Source} {perm : Permission}
    {after : List Event} (keyed : ∀ e ∈ after, Keyed s.1 e) :
    commitsAny s ⟨disk, some ⟨s, perm⟩⟩ (.lease (.revoke s) :: after) = false := by
  rewrite [commitsAny_cons]
  show (false || commitsAny s (revoke ⟨disk, some ⟨s, perm⟩⟩ s) after) = false
  rewrite [no_commit_when_fenced (revoked_is_fenced (disk := disk) (s := s) (perm := perm)) keyed]
  rfl

/-! ## One delta cannot remove and re-add a keeper -/

/-- The join check of `ViewSnapshot::apply`: every join is the proposer's,
born at this epoch (`incarnation >> 64`), and shares no keeper with a removal. -/
def admits (proposer epoch : Nat) (remove join : List Source) : Bool :=
  join.all (fun a => decide (a.1 = proposer) && decide (a.2 / 2 ^ 64 = epoch) &&
    !(remove.any (fun r => decide (r.1 = a.1))))

theorem admitted_delta_keeps_keepers_apart {proposer epoch : Nat} {remove join : List Source}
    (ok : admits proposer epoch remove join = true) :
    ∀ a ∈ join, ∀ r ∈ remove, r.1 ≠ a.1 := by
  intro a ha r hr same
  have each : (decide (a.1 = proposer) && decide (a.2 / 2 ^ 64 = epoch) &&
      !(remove.any (fun r => decide (r.1 = a.1)))) = true := List.all_eq_true.mp ok a ha
  have hit : remove.any (fun r => decide (r.1 = a.1)) = true :=
    List.any_eq_true.mpr ⟨r, hr, decide_eq_true same⟩
  rewrite [hit, Bool.not_true, Bool.and_false] at each
  cases each

/-! ## Mutation controls -/

section Controls

def old : Source := (1, 2 ^ 64 + 7)
def fresh : Source := (1, 3 * 2 ^ 64 + 9)
def live : Lease := ⟨old, 4, 1, true⟩

/-- Keep assigning after observing one's own removal: an observer that
never revokes. -/
def refreshNoFence (installed : Option Source) (slot : Slot) : Option Source × Slot :=
  (installed, slot)

/-- Match the replacement by keeper id alone. -/
def fenceByKeeper (members : List Source) (s : Source) (slot : Slot) : Option Source × Slot :=
  if members.any (fun m => decide (m.1 = s.1)) then (some s, slot) else (none, revoke slot s)

/-- Publish the view before the local fence: the intermediate turn. -/
def publishFirst (members : List Source) (t : Turn) : Turn := ⟨members, t.installed, t.slot⟩

/-- Admit removal and rejoin in one delta. -/
def admitsOverlap (proposer epoch : Nat) (join : List Source) : Bool :=
  join.all (fun a => decide (a.1 = proposer) && decide (a.2 / 2 ^ 64 = epoch))

theorem control_apply_fence :
    let slot : Slot := ⟨some old, some ⟨old, .active live⟩⟩
    -- an observer that keeps the lease lets the removed incarnation commit
    (commitsAny old (refreshNoFence (some old) slot).2 [.assign old] = true ∧
      commitsAny old (refresh [fresh] true (some old) slot).2 [.assign old] = false) ∧
    -- matching by keeper id keeps the old incarnation after a rejoin
    (commitsAny old (fenceByKeeper [fresh] old slot).2 [.assign old] = true) ∧
    -- publishing first exposes a current view without the incarnation
    -- while it still holds authority
    (authority (publishFirst [fresh] ⟨[old], some old, slot⟩).slot.state = some old ∧
      authority (applyPrefix [fresh] true ⟨[old], some old, slot⟩).slot.state = none) ∧
    -- one delta removing and re-adding keeper 1
    (admitsOverlap 1 3 [fresh] = true ∧ admits 1 3 [old] [fresh] = false) := by
  decide

end Controls

end Logkeeper.Feed.ApplyFence
