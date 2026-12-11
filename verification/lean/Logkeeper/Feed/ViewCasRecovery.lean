namespace Logkeeper.Feed.ViewCasRecovery

/-! LKVIEW-CAS-RECOVERY: follow the published head after a lost CAS.

A projection of `ViewFollower::propose_observing` and `same_proposal` in
`proto/src/directory/view_chain.rs`. A `ViewLink` is an epoch and a digest. `records e`
is the signed delta stored at epoch `e`: it is created only if absent, so it
never changes once written. After a lost or ambiguous head CAS the follower
refreshes to `refreshed`, the verified signed head; a verified head at an
epoch names that epoch's record. Signing, membership checks and the
non-retryable refusals are outside the projection. -/

abbrev Link := Nat × Nat

structure Delta where
  previous : Link
  proposer : Nat
  changes : Nat
  link : Link
  deriving DecidableEq, Repr

/-- `same_proposal`. -/
def same (d : Delta) (base : Link) (proposer changes : Nat) : Bool :=
  decide (d.previous = base) && decide (d.proposer = proposer) && decide (d.changes = changes)

inductive Effect where
  | create (epoch : Nat) (delta : Delta)
  | casHead (link : Link)
  deriving DecidableEq, Repr

structure Outcome where
  result : Option Bool
  effects : List Effect
  tip : Link

/-- The record that stands at the proposal's epoch after a create-if-absent. -/
def winnerOf (records : Nat → Option Delta) (base : Link) (proposer changes digest : Nat) : Delta :=
  (records (base.1 + 1)).getD ⟨base, proposer, changes, (base.1 + 1, digest)⟩

def created (records : Nat → Option Delta) (base : Link) (proposer changes digest : Nat) : List Effect :=
  match records (base.1 + 1) with
  | none => [.create (base.1 + 1) ⟨base, proposer, changes, (base.1 + 1, digest)⟩]
  | some _ => []

/-- `propose_observing` at an explicit base. `result = none` is a retryable
or refused error. -/
def propose (tip base : Link) (proposer changes digest : Nat) (records : Nat → Option Delta)
    (casWins : Bool) (refreshed : Link) : Outcome :=
  if base.1 + 1 ≤ tip.1 then
    ⟨(records (base.1 + 1)).map (fun d => same d base proposer changes), [], tip⟩
  else if tip ≠ base then ⟨none, [], tip⟩
  else if casWins then
    ⟨some (same (winnerOf records base proposer changes digest) base proposer changes),
      created records base proposer changes digest ++
        [.casHead (winnerOf records base proposer changes digest).link],
      (winnerOf records base proposer changes digest).link⟩
  else if refreshed.1 < base.1 + 1 then
    ⟨none, created records base proposer changes digest ++
      [.casHead (winnerOf records base proposer changes digest).link], refreshed⟩
  else
    ⟨some (same (winnerOf records base proposer changes digest) base proposer changes &&
        decide ((if refreshed.1 = base.1 + 1 then refreshed
          else (winnerOf records base proposer changes digest).link) =
            (winnerOf records base proposer changes digest).link)),
      created records base proposer changes digest ++
        [.casHead (winnerOf records base proposer changes digest).link], refreshed⟩

/-- After a lost head CAS, once the refreshed signed head reaches the proposed
epoch, the proposal succeeds exactly when the immutable record at that epoch
is this proposal, and the follower now stands at the published head, even
when a helper has advanced it farther. -/
theorem lost_cas_settles_by_the_record {tip base : Link} {proposer changes digest : Nat}
    {records : Nat → Option Delta} {refreshed : Link}
    (fresh : ¬ base.1 + 1 ≤ tip.1) (atBase : tip = base) (reached : base.1 + 1 ≤ refreshed.1)
    (names : refreshed.1 = base.1 + 1 → refreshed = (winnerOf records base proposer changes digest).link) :
    (propose tip base proposer changes digest records false refreshed).result =
        some (same (winnerOf records base proposer changes digest) base proposer changes) ∧
      (propose tip base proposer changes digest records false refreshed).tip = refreshed := by
  have notAhead : ¬ tip ≠ base := fun ne => ne atBase
  have notBehind : ¬ refreshed.1 < base.1 + 1 := Nat.not_lt.mpr reached
  have committed : (if refreshed.1 = base.1 + 1 then refreshed
      else (winnerOf records base proposer changes digest).link) =
        (winnerOf records base proposer changes digest).link := by
    by_cases exact : refreshed.1 = base.1 + 1
    · rewrite [if_pos exact]; exact names exact
    · rewrite [if_neg exact]; rfl
  unfold propose
  rewrite [if_neg fresh, if_neg notAhead, if_neg Bool.false_ne_true, if_neg notBehind, committed]
  simp

/-- A positive answer always names this proposal's own record at the
proposed epoch. -/
theorem success_is_this_proposal {tip base : Link} {proposer changes digest : Nat}
    {records : Nat → Option Delta} {casWins : Bool} {refreshed : Link}
    (ok : (propose tip base proposer changes digest records casWins refreshed).result = some true) :
    ∃ d, (records (base.1 + 1) = some d ∨ d = winnerOf records base proposer changes digest) ∧
      same d base proposer changes = true := by
  unfold propose at ok
  by_cases retry : base.1 + 1 ≤ tip.1
  · rewrite [if_pos retry] at ok
    cases stored : records (base.1 + 1) with
    | none => rewrite [stored] at ok; simp at ok
    | some d =>
      rewrite [stored] at ok
      exact ⟨d, Or.inl rfl, Option.some.inj ok⟩
  · rewrite [if_neg retry] at ok
    by_cases moved : tip ≠ base
    · rewrite [if_pos moved] at ok; simp at ok
    · rewrite [if_neg moved] at ok
      refine ⟨winnerOf records base proposer changes digest, Or.inr rfl, ?_⟩
      cases casWins with
      | true =>
        rewrite [if_pos rfl] at ok
        exact Option.some.inj ok
      | false =>
        rewrite [if_neg Bool.false_ne_true] at ok
        by_cases behind : refreshed.1 < base.1 + 1
        · rewrite [if_pos behind] at ok; simp at ok
        · rewrite [if_neg behind] at ok
          have both := Option.some.inj ok
          simp only [Bool.and_eq_true] at both
          exact both.1

/-- Repeating a proposal whose epoch the follower already reached creates no
record, writes no head and keeps the follower's epoch. -/
theorem repeated_proposal_changes_nothing {tip base : Link} {proposer changes digest : Nat}
    {records : Nat → Option Delta} {casWins : Bool} {refreshed : Link} (retry : base.1 + 1 ≤ tip.1) :
    (propose tip base proposer changes digest records casWins refreshed).effects = [] ∧
      (propose tip base proposer changes digest records casWins refreshed).tip = tip := by
  unfold propose
  rewrite [if_pos retry]
  exact ⟨rfl, rfl⟩

/-- A lost CAS whose refreshed head is still behind the proposed epoch is not
reported as a success. -/
theorem lost_cas_behind_is_not_success {tip base : Link} {proposer changes digest : Nat}
    {records : Nat → Option Delta} {refreshed : Link}
    (fresh : ¬ base.1 + 1 ≤ tip.1) (atBase : tip = base) (behind : refreshed.1 < base.1 + 1) :
    (propose tip base proposer changes digest records false refreshed).result = none := by
  have notAhead : ¬ tip ≠ base := fun ne => ne atBase
  unfold propose
  rewrite [if_neg fresh, if_neg notAhead, if_neg Bool.false_ne_true, if_pos behind]
  rfl

/-! ## Mutation controls -/

section Controls

def ours : Delta := ⟨(1, 11), 7, 3, (2, 20)⟩
def theirs : Delta := ⟨(1, 11), 8, 4, (2, 21)⟩

def helperWon : Nat → Option Delta := fun e => if e = 2 then some theirs else none

/-- Return success from an unverified head, or acknowledge another
proposal's record: success once the head reached the epoch. -/
def acknowledgeAnyHead (tip base : Link) (refreshed : Link) : Option Bool :=
  if base.1 + 1 ≤ tip.1 then some true
  else if refreshed.1 < base.1 + 1 then none else some true

/-- Leave the follower behind after a helper advanced the head. -/
def staleTip (base : Link) : Link := base

/-- Advance another epoch on retry: rebase onto the current tip. -/
def rebasedRetry (tip : Link) (proposer changes digest : Nat) (records : Nat → Option Delta) : List Effect :=
  created records tip proposer changes digest ++ [.casHead (winnerOf records tip proposer changes digest).link]

theorem control_cas_recovery :
    (propose (1, 11) (1, 11) 7 3 20 helperWon false (3, 30)).result = some false ∧
      acknowledgeAnyHead (1, 11) (1, 11) (3, 30) = some true ∧
      (propose (1, 11) (1, 11) 7 3 20 helperWon false (3, 30)).tip = (3, 30) ∧
      (staleTip (1, 11)).1 < 2 ∧
      (propose (2, 20) (1, 11) 7 3 20 helperWon true (2, 20)).effects = [] ∧
      rebasedRetry (2, 20) 7 3 20 helperWon ≠ [] := by
  decide

end Controls

end Logkeeper.Feed.ViewCasRecovery
