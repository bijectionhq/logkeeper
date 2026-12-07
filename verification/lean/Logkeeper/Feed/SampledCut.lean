namespace Logkeeper.Feed.SampledCut

/-! POOLFEED-OWNER-SAMPLED-CUT: keep the source cut fixed during drain.

A projection of `SegmentStore::{sample_source_cut,source_watermark}` in
`keeper/src/store.rs`, of `Committer::source_cut` in
`keeper/src/store/commit.rs`, and of `StreamWal::{watermark,close_time}` in
`keeper/src/store/source_wal.rs`.

The committer is reduced to its decided advance high water per scope
(`queue.advance_high`, which counts decided observations in both WAL
buffers) and its wall clock. The source identity is the scope's current
lease (`source_identity`); the lease check at the sampled time is a
predicate. A stream's source WAL head keeps its numbered high water, the
scope offset its numbered prefix covers, its durable time floor and whether
the stream is bounded by a range transition. Scopes, streams and keepers are
numbers.

Scope edges. That the decided offset includes staged observations, that the
time floor is durable and monotone across opens, and that later assignments
stay above it are POOLFEED-OWNER-SOURCE-TIME; numbering toward the cut is
POOLFEED-OWNER-SOURCE and POOLFEED-OWNER-SEND; the lease is LKVIEW-LEASE. -/

structure Source where
  keeper : Nat
  incarnation : Nat
  deriving DecidableEq, Repr

structure Cut where
  source : Source
  scope : Nat
  offset : Nat
  atUs : Int
  deriving DecidableEq, Repr

structure Commit where
  decided : Nat → Nat
  clock : Int

/-- `sample_source_cut`: the scope's identity, its decided offset and the
clock, after the lease check at that time. -/
def sample (c : Commit) (identity : Nat → Source) (leaseOk : Nat → Source → Int → Bool) (scope : Nat) : Option Cut :=
  if leaseOk scope (identity scope) c.clock = true then some ⟨identity scope, scope, c.decided scope, c.clock⟩ else none

theorem sample_binds {c : Commit} {identity : Nat → Source} {leaseOk : Nat → Source → Int → Bool} {scope : Nat} {cut : Cut}
    (h : sample c identity leaseOk scope = some cut) :
    cut.source = identity scope ∧ cut.scope = scope ∧ cut.offset = c.decided scope ∧ cut.atUs = c.clock ∧
      leaseOk scope cut.source cut.atUs = true := by
  unfold sample at h
  by_cases ok : leaseOk scope (identity scope) c.clock = true
  · rw [if_pos ok] at h
    simp only [Option.some.injEq] at h
    subst h
    exact ⟨rfl, rfl, rfl, rfl, ok⟩
  · rw [if_neg ok] at h
    cases h

structure Position where
  stream : Nat
  source : Source
  sequence : Nat
  deriving DecidableEq, Repr

structure Head where
  high : Nat
  offset : Nat
  timeFloor : Int
  bounded : Bool
  deriving DecidableEq, Repr

inductive Result where
  | refused
  | notYet
  | certified (through : Position) (atUs : Int)
  deriving DecidableEq, Repr

/-- `source_watermark` then `StreamWal::watermark` and `close_time`: refuse a
cut of another scope or incarnation; certify only when the stream's numbered
tail is the position given and covers the cut's offset. -/
def watermark (scopeOf : Nat → Nat) (walSource : Source) (head : Head) (through : Position) (cut : Cut) :
    Result × Head :=
  if cut.scope ≠ scopeOf through.stream ∨ cut.source ≠ through.source then (.refused, head)
  else if through.source ≠ walSource ∨ through.sequence ≠ head.high ∨ head.offset < cut.offset ∨ head.bounded = true then
    (.notYet, head)
  else (.certified through (max head.timeFloor cut.atUs), { head with timeFloor := max head.timeFloor cut.atUs })

/-- A certification is for the cut's own scope and incarnation, through the
stream's numbered tail, which covers the cut's offset; its time is at least
the cut's time and is the saved time floor. -/
theorem certified_covers {scopeOf : Nat → Nat} {walSource : Source} {head head' : Head} {through th : Position}
    {cut : Cut} {t : Int} (h : watermark scopeOf walSource head through cut = (.certified th t, head')) :
    cut.scope = scopeOf through.stream ∧ cut.source = through.source ∧ through.source = walSource ∧
      through.sequence = head.high ∧ cut.offset ≤ head.offset ∧ th = through ∧ cut.atUs ≤ t ∧
      head'.timeFloor = t := by
  unfold watermark at h
  by_cases r : cut.scope ≠ scopeOf through.stream ∨ cut.source ≠ through.source
  · rw [if_pos r] at h
    simp at h
  · rw [if_neg r] at h
    by_cases n : through.source ≠ walSource ∨ through.sequence ≠ head.high ∨ head.offset < cut.offset ∨ head.bounded = true
    · rw [if_pos n] at h
      simp at h
    · rw [if_neg n] at h
      simp only [Prod.mk.injEq, Result.certified.injEq] at h
      obtain ⟨⟨hth, ht⟩, hhead⟩ := h
      have scope : cut.scope = scopeOf through.stream := Classical.byContradiction (fun ne => r (Or.inl ne))
      have src : cut.source = through.source := Classical.byContradiction (fun ne => r (Or.inr ne))
      have wal : through.source = walSource := Classical.byContradiction (fun ne => n (Or.inl ne))
      have seq : through.sequence = head.high := Classical.byContradiction (fun ne => n (Or.inr (Or.inl ne)))
      have cover : cut.offset ≤ head.offset := Nat.not_lt.mp (fun lt => n (Or.inr (Or.inr (Or.inl lt))))
      subst hth
      subst ht
      subst hhead
      exact ⟨scope, src, wal, seq, cover, rfl, Int.le_max_right _ _, rfl⟩

/-- Any stream of the cut's scope can certify the cut's time once its
forwarded tail covers the cut's offset. -/
theorem covered_stream_certifies {scopeOf : Nat → Nat} {walSource : Source} {head : Head} {through : Position}
    {cut : Cut} (scope : cut.scope = scopeOf through.stream) (src : cut.source = through.source)
    (wal : through.source = walSource) (seq : through.sequence = head.high) (cover : cut.offset ≤ head.offset)
    (open_ : head.bounded = false) :
    (watermark scopeOf walSource head through cut).1 = .certified through (max head.timeFloor cut.atUs) := by
  have r : ¬ (cut.scope ≠ scopeOf through.stream ∨ cut.source ≠ through.source) := by
    intro h
    rcases h with h | h
    · exact h scope
    · exact h src
  have n : ¬ (through.source ≠ walSource ∨ through.sequence ≠ head.high ∨ head.offset < cut.offset ∨ head.bounded = true) := by
    intro h
    rcases h with h | h | h | h
    · exact h wal
    · exact h seq
    · exact Nat.lt_irrefl _ (Nat.lt_of_lt_of_le h cover)
    · rw [open_] at h
      cases h
  unfold watermark
  rw [if_neg r, if_neg n] <;> rfl

/-! ## The cut stays fixed while newer batches are decided -/

/-- One drain step closes the sampled cut against the stream's head. The
committer's state at closing time is not an input. -/
def close (_now : Commit) (scopeOf : Nat → Nat) (walSource : Source) (head : Head) (through : Position) (cut : Cut) :
    Result × Head :=
  watermark scopeOf walSource head through cut

/-- Newer decided batches cannot postpone an already-covered cut: closing it
gives the same certification whatever the committer has decided since. -/
theorem newer_batches_do_not_postpone (now now' : Commit) (scopeOf : Nat → Nat) (walSource : Source) (head : Head)
    (through : Position) (cut : Cut) :
    close now scopeOf walSource head through cut = close now' scopeOf walSource head through cut := rfl

/-- The certified time is the sampled time (or the later saved floor), not
the clock at closing. -/
theorem certified_time_is_sampled {now : Commit} {scopeOf : Nat → Nat} {walSource : Source} {head head' : Head}
    {through th : Position} {cut : Cut} {t : Int}
    (h : close now scopeOf walSource head through cut = (.certified th t, head')) :
    t = max head.timeFloor cut.atUs := by
  unfold close watermark at h
  by_cases r : cut.scope ≠ scopeOf through.stream ∨ cut.source ≠ through.source
  · rw [if_pos r] at h
    simp at h
  · rw [if_neg r] at h
    by_cases n : through.source ≠ walSource ∨ through.sequence ≠ head.high ∨ head.offset < cut.offset ∨ head.bounded = true
    · rw [if_pos n] at h
      simp at h
    · rw [if_neg n] at h
      simp only [Prod.mk.injEq, Result.certified.injEq] at h
      exact h.1.2.symm

/-- A drain that numbers at least one more scope offset per round reaches a
fixed cut within `cut - head` rounds, while traffic keeps deciding newer
offsets. -/
theorem fixed_cut_is_reached (head0 cutOffset k : Nat) (enough : cutOffset - head0 ≤ k) : cutOffset ≤ head0 + k := by
  omega

/-! ## Mutation controls -/

section Controls

def src1 : Source := ⟨1, 7⟩
def src2 : Source := ⟨1, 8⟩
def scopes : Nat → Nat := fun _ => 4
def busyCommit : Commit := ⟨fun _ => 30, 900⟩
def head10 : Head := ⟨5, 10, 0, false⟩
def through5 : Position := ⟨2, src1, 5⟩
def cut10 : Cut := ⟨src1, 4, 10, 100⟩

/-- Resample the cut when closing it. -/
def closeResample (now : Commit) (scopeOf : Nat → Nat) (walSource : Source) (head : Head) (through : Position) (cut : Cut) :
    Result × Head :=
  watermark scopeOf walSource head through { cut with offset := now.decided cut.scope, atUs := now.clock }

/-- Compare against the latest decided scope offset. -/
def closeLatest (now : Commit) (scopeOf : Nat → Nat) (walSource : Source) (head : Head) (through : Position) (cut : Cut) :
    Result × Head :=
  watermark scopeOf walSource head through { cut with offset := max cut.offset (now.decided cut.scope) }

theorem control_postponed :
    (close busyCommit scopes src1 head10 through5 cut10).1 = .certified through5 100 ∧
      (closeResample busyCommit scopes src1 head10 through5 cut10).1 = .notYet ∧
      (closeLatest busyCommit scopes src1 head10 through5 cut10).1 = .notYet := by
  decide

/-- A traffic schedule that decides one offset per round, as fast as the
drain numbers: the latest decided offset is never covered. -/
theorem control_chase (head0 decided0 k : Nat) (behind : head0 < decided0) : ¬ (decided0 + k ≤ head0 + k) := by
  omega

/-- Accept a cut across source incarnations or scopes. -/
def watermarkAnyCut (scopeOf : Nat → Nat) (walSource : Source) (head : Head) (through : Position) (cut : Cut) :
    Result × Head :=
  if through.source ≠ walSource ∨ through.sequence ≠ head.high ∨ head.offset < cut.offset ∨ head.bounded = true then
    (.notYet, head)
  else (.certified through (max head.timeFloor cut.atUs), { head with timeFloor := max head.timeFloor cut.atUs })

theorem control_other_incarnation :
    (watermark scopes src1 head10 through5 { cut10 with source := src2 }).1 = .refused ∧
      (watermarkAnyCut scopes src1 head10 through5 { cut10 with source := src2 }).1 = .certified through5 100 := by
  decide

theorem control_other_scope :
    (watermark scopes src1 head10 through5 { cut10 with scope := 3 }).1 = .refused ∧
      (watermarkAnyCut scopes src1 head10 through5 { cut10 with scope := 3 }).1 = .certified through5 100 := by
  decide

end Controls

end Logkeeper.Feed.SampledCut
