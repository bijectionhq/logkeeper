import Logkeeper.Feed.ViewCasRecovery
import Logkeeper.Feed.ApplyFence

namespace Logkeeper.Feed.ViewPropose

/-! LKVIEW-PROPOSE: settle a view proposal at its explicit base.

Composes the settlement projection of `Feed/ViewCasRecovery.lean`
(`ViewFollower::propose_observing` and `same_proposal` in
`proto/src/directory/view_chain.rs`) with the observer projection of
`Feed/ApplyFence.lean` (`fence_departed` in `server/src/membership.rs`,
`SourceLeases::revoke` in `keeper/src/store/source_lease.rs`).

`same_proposal` compares the delta's predecessor link, its proposer and its
changes; the signing time, and so the record's digest, is not part of a
proposal's identity, so a retry re-signed at a later `signed_ms` still
recognises its own record. The target epoch is always `base.epoch + 1`.

`propose_observing` has one of six outcomes. It answers from the stored
record when the follower already reached the epoch, refuses when it is not
at the base, follows a helper whose head already passed the epoch, publishes
its winner after a successful head CAS, follows the published head after a
lost or ambiguous head CAS, or fails. The three paths that change the
follower's view either run `before_apply` on the verified view and then
`install` it (the CAS success path), or hand `before_apply` to
`refresh_observing`, which does the same. `PoolView::propose` passes
`fence_departed(store, scope, installed, None)` as that observer. -/

abbrev Link := ViewCasRecovery.Link
abbrev Delta := ViewCasRecovery.Delta
abbrev Source := ReopenFence.Source

/-! ## A proposal is its base, its proposer and its changes -/

theorem same_of_identity {d : Delta} {base : Link} {proposer changes : Nat}
    (atBase : d.previous = base) (mine : d.proposer = proposer) (ours : d.changes = changes) :
    ViewCasRecovery.same d base proposer changes = true := by
  simp [ViewCasRecovery.same, atBase, mine, ours]

theorem same_needs_the_base {d : Delta} {base : Link} {proposer changes : Nat}
    (other : d.previous ≠ base) : ViewCasRecovery.same d base proposer changes = false := by
  simp [ViewCasRecovery.same, other]

theorem same_needs_the_proposer {d : Delta} {base : Link} {proposer changes : Nat}
    (other : d.proposer ≠ proposer) : ViewCasRecovery.same d base proposer changes = false := by
  simp [ViewCasRecovery.same, other]

theorem same_needs_the_changes {d : Delta} {base : Link} {proposer changes : Nat}
    (other : d.changes ≠ changes) : ViewCasRecovery.same d base proposer changes = false := by
  simp [ViewCasRecovery.same, other]

/-! ## Settling at the explicit base -/

/-- Repeating a proposal once the follower reached its epoch answers from the
immutable record at `base.epoch + 1`, whatever digest the retry signed,
creates nothing, writes no head and keeps the follower's epoch: the retry is
never rebased onto the current tip. -/
theorem retry_settles_by_the_stored_record {tip base : Link} {proposer changes digest : Nat}
    {records : Nat → Option Delta} {casWins : Bool} {refreshed : Link} {d : Delta}
    (retry : base.1 + 1 ≤ tip.1) (stored : records (base.1 + 1) = some d) :
    (ViewCasRecovery.propose tip base proposer changes digest records casWins refreshed).result =
        some (ViewCasRecovery.same d base proposer changes) ∧
      (ViewCasRecovery.propose tip base proposer changes digest records casWins refreshed).effects = [] ∧
      (ViewCasRecovery.propose tip base proposer changes digest records casWins refreshed).tip = tip := by
  unfold ViewCasRecovery.propose
  rw [if_pos retry, stored]
  exact ⟨rfl, rfl, rfl⟩

/-- A repeated winner reports success. -/
theorem repeated_winner_succeeds {tip base : Link} {proposer changes digest : Nat}
    {records : Nat → Option Delta} {casWins : Bool} {refreshed : Link} {d : Delta}
    (retry : base.1 + 1 ≤ tip.1) (stored : records (base.1 + 1) = some d)
    (atBase : d.previous = base) (mine : d.proposer = proposer) (ours : d.changes = changes) :
    (ViewCasRecovery.propose tip base proposer changes digest records casWins refreshed).result = some true := by
  rw [(retry_settles_by_the_stored_record (proposer := proposer) (changes := changes) (digest := digest)
    (casWins := casWins) (refreshed := refreshed)
    retry stored).1, same_of_identity atBase mine ours]

/-- Losing the head CAS to a helper succeeds when this proposal's record won
the target epoch. -/
theorem helper_cas_reports_won {tip base : Link} {proposer changes digest : Nat}
    {records : Nat → Option Delta} {refreshed : Link} {d : Delta}
    (fresh : ¬ base.1 + 1 ≤ tip.1) (atTip : tip = base) (reached : base.1 + 1 ≤ refreshed.1)
    (names : refreshed.1 = base.1 + 1 →
      refreshed = (ViewCasRecovery.winnerOf records base proposer changes digest).link)
    (stored : records (base.1 + 1) = some d)
    (atBase : d.previous = base) (mine : d.proposer = proposer) (ours : d.changes = changes) :
    (ViewCasRecovery.propose tip base proposer changes digest records false refreshed).result = some true := by
  have winner : ViewCasRecovery.winnerOf records base proposer changes digest = d := by
    simp [ViewCasRecovery.winnerOf, stored]
  rw [(ViewCasRecovery.lost_cas_settles_by_the_record fresh atTip reached names).1, winner,
    same_of_identity atBase mine ours]

/-- A helper's different proposal at the target epoch is reported as lost,
never as this proposal's success, even with identical changes. -/
theorem helper_cas_other_proposer_fails {tip base : Link} {proposer changes digest : Nat}
    {records : Nat → Option Delta} {refreshed : Link} {d : Delta}
    (fresh : ¬ base.1 + 1 ≤ tip.1) (atTip : tip = base) (reached : base.1 + 1 ≤ refreshed.1)
    (names : refreshed.1 = base.1 + 1 →
      refreshed = (ViewCasRecovery.winnerOf records base proposer changes digest).link)
    (stored : records (base.1 + 1) = some d) (other : d.proposer ≠ proposer) :
    (ViewCasRecovery.propose tip base proposer changes digest records false refreshed).result = some false := by
  have winner : ViewCasRecovery.winnerOf records base proposer changes digest = d := by
    simp [ViewCasRecovery.winnerOf, stored]
  rw [(ViewCasRecovery.lost_cas_settles_by_the_record fresh atTip reached names).1, winner,
    same_needs_the_proposer other]

/-! ## The observer runs before the follower uses the new view -/

inductive Action where
  /-- `before_apply` on a verified view with these members. -/
  | observe (members : List Source)
  /-- `install`: the view becomes the follower's current view. -/
  | install (members : List Source)

/-- The outcome of one `propose_observing` call. -/
inductive Path where
  | settled
  | busy
  /-- The head already passed the epoch; `refresh_observing` publishes the
  verified prefix, or fails with `none`. -/
  | helperAhead (refreshed : Option (List Source))
  | casWon (members : List Source)
  /-- A lost or ambiguous head CAS; `refresh_observing` as above. -/
  | casLost (refreshed : Option (List Source))
  | failed

/-- `before_apply(&view)` then `install`, in `propose_observing` and in
`refresh_observing` alike. -/
def publication : Option (List Source) → List Action
  | some m => [.observe m, .install m]
  | none => []

def actions : Path → List Action
  | .settled => []
  | .busy => []
  | .helperAhead r => publication r
  | .casWon m => publication (some m)
  | .casLost r => publication r
  | .failed => []

/-- Every outcome publishes nothing or one observed view. -/
theorem every_path_observes_before_install (path : Path) : ∃ r, actions path = publication r := by
  cases path with
  | settled => exact ⟨none, rfl⟩
  | busy => exact ⟨none, rfl⟩
  | helperAhead r => exact ⟨r, rfl⟩
  | casWon m => exact ⟨some m, rfl⟩
  | casLost r => exact ⟨r, rfl⟩
  | failed => exact ⟨none, rfl⟩

/-- The follower and lease slot under the observer `fence_departed` with an
installed incarnation (the caught-up flag only matters for a recovered one). -/
def perform (t : ApplyFence.Turn) : Action → ApplyFence.Turn
  | .observe m =>
    ⟨t.current, (ReopenFence.refresh m true t.installed t.slot).1, (ReopenFence.refresh m true t.installed t.slot).2⟩
  | .install m => ⟨m, t.installed, t.slot⟩

def performAll (t : ApplyFence.Turn) : List Action → ApplyFence.Turn
  | [] => t
  | a :: rest => performAll (perform t a) rest

theorem publication_applies_the_prefix (t : ApplyFence.Turn) (m : List Source) :
    performAll t (publication (some m)) = ApplyFence.applyPrefix m true t := rfl

theorem propose_turn (path : Path) (t : ApplyFence.Turn) :
    performAll t (actions path) = t ∨ ∃ m, performAll t (actions path) = ApplyFence.applyPrefix m true t := by
  obtain ⟨r, h⟩ := every_path_observes_before_install path
  rw [h]
  cases r with
  | none => exact Or.inl rfl
  | some m => exact Or.inr ⟨m, rfl⟩

/-- Whichever outcome a proposal has, including a helper's CAS, once the
follower's current view no longer holds its installed incarnation that
incarnation's local lease is already revoked, it is no longer installed, and
it commits nothing afterwards. -/
theorem departed_incarnation_is_revoked {path : Path} {current : List Source} {disk : Option Source}
    {s : Source} {perm : ReopenFence.Permission} {events : List ApplyFence.Event}
    (keyed : ∀ e ∈ events, ApplyFence.Keyed s.1 e) (stillCurrent : s ∈ current)
    (absent : s ∉ (performAll ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩ (actions path)).current) :
    (performAll ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩ (actions path)).installed = none ∧
      ReopenFence.authority (performAll ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩ (actions path)).slot.state ≠
        some s ∧
      ApplyFence.commitsAny s (performAll ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩ (actions path)).slot events =
        false := by
  rcases propose_turn path ⟨current, some s, ⟨disk, some ⟨s, perm⟩⟩⟩ with unchanged | ⟨m, published⟩
  · rw [unchanged] at absent
    exact absurd stillCurrent absent
  · rw [published] at absent
    rw [published]
    have gone : s ∉ m := absent
    obtain ⟨_, uninstalled, revoked, silent⟩ :=
      ApplyFence.departed_is_fenced_before_current (caughtUp := true) (current := current) (disk := disk)
        (perm := perm) gone keyed
    exact ⟨uninstalled, revoked, silent⟩

/-! ## Mutation controls -/

section Controls

def proposal : Delta := ⟨(1, 11), 7, 3, (2, 20)⟩

def won : Nat → Option Delta := fun e => if e = 2 then some proposal else none

/-- Rebase a retry onto the current tip. -/
def rebasedResult (tip : Link) (proposer changes : Nat) (records : Nat → Option Delta) : Option Bool :=
  (records (tip.1 + 1)).map (fun d => ViewCasRecovery.same d tip proposer changes)

/-- Report the head CAS outcome itself, failing a fixed-epoch winner after a
helper's CAS. -/
def casResult (casWins : Bool) : Option Bool := some casWins

/-- An observer that keeps the local lease active. -/
def performNoFence (t : ApplyFence.Turn) : Action → ApplyFence.Turn
  | .observe _ => t
  | .install m => ⟨m, t.installed, t.slot⟩

def performAllNoFence (t : ApplyFence.Turn) : List Action → ApplyFence.Turn
  | [] => t
  | a :: rest => performAllNoFence (performNoFence t a) rest

def oldTurn : ApplyFence.Turn :=
  ⟨[ApplyFence.old], some ApplyFence.old, ⟨some ApplyFence.old, some ⟨ApplyFence.old, .active ApplyFence.live⟩⟩⟩

theorem control_rebased_retry :
    (ViewCasRecovery.propose (2, 20) (1, 11) 7 3 99 won false (2, 20)).result = some true ∧
      rebasedResult (2, 20) 7 3 won = none := by
  decide

theorem control_helper_cas :
    (ViewCasRecovery.propose (1, 11) (1, 11) 7 3 20 won false (3, 30)).result = some true ∧
      casResult false = some false := by
  decide

theorem control_other_proposer :
    ViewCasRecovery.same ⟨(1, 11), 8, 3, (2, 20)⟩ (1, 11) 7 3 = false ∧
      ViewCasRecovery.same proposal (1, 11) 7 3 = true := by
  decide

theorem control_lease_kept :
    ApplyFence.commitsAny ApplyFence.old
        (performAllNoFence oldTurn (publication (some [ApplyFence.fresh]))).slot [.assign ApplyFence.old] = true ∧
      ApplyFence.commitsAny ApplyFence.old
        (performAll oldTurn (publication (some [ApplyFence.fresh]))).slot [.assign ApplyFence.old] = false := by
  decide

/-- Installing before observing exposes the new view while the departed
incarnation still holds authority. -/
theorem control_install_first :
    (perform oldTurn (.install [ApplyFence.fresh])).current = [ApplyFence.fresh] ∧
      ReopenFence.authority (perform oldTurn (.install [ApplyFence.fresh])).slot.state = some ApplyFence.old ∧
      ReopenFence.authority (perform oldTurn (.observe [ApplyFence.fresh])).slot.state = none := by
  decide

end Controls

end Logkeeper.Feed.ViewPropose
