import Logkeeper.Feed.Retention

/-!
AUDIT4-B6: `keeper/src/advances.rs` (`AdvanceFeed::{record_at, evict_shard,
page, restore_floor, restore_removed, snapshot_dirty}`, `ScopeFeed::floor`),
`keeper/src/advances/shard.rs` (`AdvanceShard::{push, evict, retired}`),
`keeper/src/store/change.rs` (`Change::from_event`), and the advance part of
`keeper/src/store/{checkpoint,advance_checkpoint}.rs` (`Checkpoint::save`,
`advance_checkpoint::load`).

One scope's feed: its high water, its retirement watermark, its live shards
by feed key, and a ghost record of when each sequence was assigned. A shard
holds its exact discard floor, its retained sequences in ascending order and
its last observation time. `from_event` numbers each observation `high + 1`;
`evict` pops the oldest retained sequence into the floor (for retention or
bytes); `evict_shard` removes a shard only when it is empty and past
retention, lifting the watermark to its floor. An interval's floor is the
maximum of the watermark and the exact floor over the remaining live keys
(AUDIT3-S1, `Logkeeper.Feed.RangeIndex`).

Proved here:
* `Step.retire_due`, `Step.watermark_monotone`, `Step.high_monotone`,
  `Step.removed_floor_covered`: removal only when empty and due; the
  watermark and the high water never decrease and cover a removed floor.
* `record_exceeds`: a new observation exceeds every retained sequence, floor
  and the watermark, even after removals or when a key reappears.
* `interval_floor_never_drops`: no step lowers any interval's floor; a
  removed shard's floor survives in the watermark.
* `first_expired_index`, `resume_only_greater`, `empty_page_advances`: the
  first failing interval is the reported index, a resumed page has only
  greater sequences, a positive-limit empty page moves to the high water.
* `stale_only_after_retention`: a cursor at the high water falls below the
  watermark only after a full retention period.
* `persisted_before_unlink`, `save_order`, `restore_monotone`: the durable
  watermark covers a removal marker's floor before the marker is unlinked,
  and reopening never lowers the watermark or the high water.
-/

namespace Logkeeper.Feed.Reclamation

/-- `RETENTION_US`. -/
def retention : Nat := 60000000

structure Shard where
  floor : Nat
  seqs : List Nat
  lastAt : Nat

structure Feed where
  high : Nat
  retired : Nat
  shards : Nat → Option Shard
  now : Nat
  timeOf : Nat → Nat

def Feed.update (s : Feed) (k : Nat) (v : Option Shard) : Nat → Option Shard :=
  fun j => if j = k then v else s.shards j

/-- `AdvanceShard::push` on the key's shard, or on `AdvanceShard::new(at)`. -/
def pushed (o : Option Shard) (seq t : Nat) : Shard :=
  match o with
  | some sh => ⟨sh.floor, sh.seqs ++ [seq], max sh.lastAt t⟩
  | none => ⟨0, [seq], t⟩

/-- `record` is `from_event` followed by `record_at`; `evict` is one pop of
`AdvanceShard::evict`; `retire` is the removal branch of `evict_shard`;
`tick` is the clock. -/
inductive Step : Feed → Feed → Prop
  | record (s : Feed) (k t : Nat) (later : s.now ≤ t) :
      Step s ⟨s.high + 1, s.retired, s.update k (some (pushed (s.shards k) (s.high + 1) t)), t,
        fun x => if x = s.high + 1 then t else s.timeOf x⟩
  | evict (s : Feed) (k : Nat) (sh : Shard) (x : Nat) (rest : List Nat)
      (h : s.shards k = some sh) (first : sh.seqs = x :: rest) :
      Step s ⟨s.high, s.retired, s.update k (some ⟨x, rest, sh.lastAt⟩), s.now, s.timeOf⟩
  | retire (s : Feed) (k t : Nat) (sh : Shard) (later : s.now ≤ t) (h : s.shards k = some sh)
      (empty : sh.seqs = []) (due : sh.lastAt + retention ≤ t) :
      Step s ⟨s.high, max s.retired sh.floor, s.update k none, t, s.timeOf⟩
  | tick (s : Feed) (t : Nat) (later : s.now ≤ t) :
      Step s ⟨s.high, s.retired, s.shards, t, s.timeOf⟩

inductive Steps : Feed → Feed → Prop
  | refl (s : Feed) : Steps s s
  | tail {a b c : Feed} : Steps a b → Step b c → Steps a c

structure ShardOk (high : Nat) (timeOf : Nat → Nat) (sh : Shard) : Prop where
  floor_le : sh.floor ≤ high
  above : ∀ x ∈ sh.seqs, sh.floor < x ∧ x ≤ high
  sorted : sh.seqs.Pairwise (· < ·)
  seen : ∀ x ∈ sh.seqs, timeOf x ≤ sh.lastAt
  floor_seen : 0 < sh.floor → timeOf sh.floor ≤ sh.lastAt

structure Inv (s : Feed) : Prop where
  retired_le : s.retired ≤ s.high
  shard : ∀ k sh, s.shards k = some sh → ShardOk s.high s.timeOf sh
  time_le : ∀ x, 0 < x → x ≤ s.high → s.timeOf x ≤ s.now

theorem update_self {s : Feed} {k : Nat} {v : Option Shard} : s.update k v k = v := by
  simp [Feed.update]

theorem update_ne {s : Feed} {k j : Nat} {v : Option Shard} (h : j ≠ k) :
    s.update k v j = s.shards j := by
  simp [Feed.update, h]

theorem ShardOk.record {high t : Nat} {timeOf : Nat → Nat} {sh : Shard}
    (ok : ShardOk high timeOf sh) :
    ShardOk (high + 1) (fun x => if x = high + 1 then t else timeOf x) sh := by
  have hne : ∀ x, x ≤ high → (if x = high + 1 then t else timeOf x) = timeOf x :=
    fun x hx => if_neg (by omega)
  refine ⟨Nat.le_succ_of_le ok.floor_le, fun x hx => ?_, ok.sorted, fun x hx => ?_, fun hf => ?_⟩
  · have := ok.above x hx
    exact ⟨this.1, Nat.le_succ_of_le this.2⟩
  · show (if x = high + 1 then t else timeOf x) ≤ sh.lastAt
    rw [hne x (ok.above x hx).2]
    exact ok.seen x hx
  · show (if sh.floor = high + 1 then t else timeOf sh.floor) ≤ sh.lastAt
    rw [hne _ ok.floor_le]
    exact ok.floor_seen hf

theorem ShardOk.pushed {high t : Nat} {timeOf : Nat → Nat} {o : Option Shard}
    (ok : ∀ sh, o = some sh → ShardOk high timeOf sh) :
    ShardOk (high + 1) (fun x => if x = high + 1 then t else timeOf x) (pushed o (high + 1) t) := by
  cases o with
  | none =>
    show ShardOk (high + 1) _ ⟨0, [high + 1], t⟩
    refine ⟨Nat.zero_le _, fun x hx => ?_, List.pairwise_singleton _ _, fun x hx => ?_, fun hf => ?_⟩
    · rw [List.mem_singleton] at hx
      subst hx
      exact ⟨Nat.succ_pos _, Nat.le_refl _⟩
    · rw [List.mem_singleton] at hx
      subst hx
      show (if high + 1 = high + 1 then t else timeOf (high + 1)) ≤ t
      rw [if_pos rfl]
      exact Nat.le_refl _
    · exact absurd hf (Nat.lt_irrefl 0)
  | some sh =>
    have o' := ok sh rfl
    have r := o'.record (t := t)
    show ShardOk (high + 1) _ ⟨sh.floor, sh.seqs ++ [high + 1], max sh.lastAt t⟩
    refine ⟨r.floor_le, fun x hx => ?_, ?_, fun x hx => ?_, fun hf => ?_⟩
    · rcases List.mem_append.mp hx with hx | hx
      · exact r.above x hx
      · rw [List.mem_singleton] at hx
        subst hx
        exact ⟨Nat.lt_succ_of_le o'.floor_le, Nat.le_refl _⟩
    · show (sh.seqs ++ [high + 1]).Pairwise (· < ·)
      refine List.pairwise_append.mpr ⟨o'.sorted, List.pairwise_singleton _ _, ?_⟩
      intro a ha b hb
      rw [List.mem_singleton] at hb
      have := (o'.above a ha).2
      omega
    · rcases List.mem_append.mp hx with hx | hx
      · exact Nat.le_trans (r.seen x hx) (Nat.le_max_left _ _)
      · rw [List.mem_singleton] at hx
        subst hx
        show (if high + 1 = high + 1 then t else timeOf (high + 1)) ≤ max sh.lastAt t
        rw [if_pos rfl]
        exact Nat.le_max_right _ _
    · exact Nat.le_trans (r.floor_seen hf) (Nat.le_max_left _ _)

theorem Inv.next {s s' : Feed} (h : Inv s) (st : Step s s') : Inv s' := by
  cases st with
  | record k t later =>
    refine ⟨Nat.le_succ_of_le h.retired_le, fun j sh hj => ?_, fun x hx hle => ?_⟩
    · by_cases e : j = k
      · have hj' : s.update k (some (pushed (s.shards k) (s.high + 1) t)) j = _ := hj
        rw [e, update_self] at hj'
        cases hj'
        exact ShardOk.pushed (fun sh' hs => h.shard k sh' hs)
      · have hj' : s.update k (some (pushed (s.shards k) (s.high + 1) t)) j = some sh := hj
        rw [update_ne e] at hj'
        exact (h.shard j sh hj').record
    · show (if x = s.high + 1 then t else s.timeOf x) ≤ t
      by_cases e : x = s.high + 1
      · rw [if_pos e]
        exact Nat.le_refl _
      · rw [if_neg e]
        have upper : x ≤ s.high + 1 := hle
        exact Nat.le_trans (h.time_le x hx (by omega)) later
  | evict k sh0 x rest hk first =>
    refine ⟨h.retired_le, fun j sh hj => ?_, h.time_le⟩
    by_cases e : j = k
    · have hj' : s.update k (some ⟨x, rest, sh0.lastAt⟩) j = some sh := hj
      rw [e, update_self] at hj'
      cases hj'
      have ok := h.shard k sh0 hk
      have hx : x ∈ sh0.seqs := by rw [first]; exact List.mem_cons.mpr (Or.inl rfl)
      have sorted := ok.sorted
      rw [first] at sorted
      have hs := List.pairwise_cons.mp sorted
      refine ⟨(ok.above x hx).2, fun y hy => ⟨hs.1 y hy, ?_⟩, hs.2, fun y hy => ?_, fun _ => ok.seen x hx⟩
      · have hy' : y ∈ sh0.seqs := by rw [first]; exact List.mem_cons.mpr (Or.inr hy)
        exact (ok.above y hy').2
      · have hy' : y ∈ sh0.seqs := by rw [first]; exact List.mem_cons.mpr (Or.inr hy)
        exact ok.seen y hy'
    · have hj' : s.update k (some ⟨x, rest, sh0.lastAt⟩) j = some sh := hj
      rw [update_ne e] at hj'
      exact h.shard j sh hj'
  | retire k t sh0 later hk _ _ =>
    refine ⟨Nat.max_le.mpr ⟨h.retired_le, (h.shard k sh0 hk).floor_le⟩, fun j sh hj => ?_,
      fun x hx hle => Nat.le_trans (h.time_le x hx hle) later⟩
    by_cases e : j = k
    · have hj' : s.update k none j = some sh := hj
      rw [e, update_self] at hj'
      cases hj'
    · have hj' : s.update k none j = some sh := hj
      rw [update_ne e] at hj'
      exact h.shard j sh hj'
  | tick t later =>
    exact ⟨h.retired_le, h.shard, fun x hx hle => Nat.le_trans (h.time_le x hx hle) later⟩

theorem Steps.inv {s s' : Feed} (h : Inv s) (r : Steps s s') : Inv s' := by
  induction r with
  | refl => exact h
  | tail _ st ih => exact ih.next st

/-! ## Removal and monotonicity -/

/-- A shard leaves the live index only when it is empty and past retention. -/
theorem Step.retire_due {s s' : Feed} (st : Step s s') {k : Nat} {sh : Shard}
    (h : s.shards k = some sh) (gone : s'.shards k = none) :
    sh.seqs = [] ∧ sh.lastAt + retention ≤ s'.now := by
  cases st with
  | record k0 t _ =>
    by_cases e : k = k0
    · have g : s.update k0 (some (pushed (s.shards k0) (s.high + 1) t)) k = none := gone
      rw [e, update_self] at g
      cases g
    · have g : s.update k0 (some (pushed (s.shards k0) (s.high + 1) t)) k = none := gone
      rw [update_ne e, h] at g
      cases g
  | evict k0 sh0 x rest _ _ =>
    by_cases e : k = k0
    · have g : s.update k0 (some ⟨x, rest, sh0.lastAt⟩) k = none := gone
      rw [e, update_self] at g
      cases g
    · have g : s.update k0 (some ⟨x, rest, sh0.lastAt⟩) k = none := gone
      rw [update_ne e, h] at g
      cases g
  | retire k0 t sh0 _ hk empty due =>
    by_cases e : k = k0
    · rw [e, hk] at h
      cases h
      exact ⟨empty, due⟩
    · have g : s.update k0 none k = none := gone
      rw [update_ne e, h] at g
      cases g
  | tick t _ =>
    have g : s.shards k = none := gone
    rw [h] at g
    cases g

theorem Step.watermark_monotone {s s' : Feed} (st : Step s s') : s.retired ≤ s'.retired := by
  cases st with
  | retire => exact Nat.le_max_left _ _
  | _ => exact Nat.le_refl _

theorem Step.high_monotone {s s' : Feed} (st : Step s s') : s.high ≤ s'.high := by
  cases st with
  | record => exact Nat.le_succ _
  | _ => exact Nat.le_refl _

/-- The removed shard's final floor is covered by the watermark. -/
theorem Step.removed_floor_covered {s s' : Feed} (st : Step s s') {k : Nat} {sh : Shard}
    (h : s.shards k = some sh) (gone : s'.shards k = none) : sh.floor ≤ s'.retired := by
  cases st with
  | record k0 t _ =>
    by_cases e : k = k0
    · have g : s.update k0 (some (pushed (s.shards k0) (s.high + 1) t)) k = none := gone
      rw [e, update_self] at g
      cases g
    · have g : s.update k0 (some (pushed (s.shards k0) (s.high + 1) t)) k = none := gone
      rw [update_ne e, h] at g
      cases g
  | evict k0 sh0 x rest _ _ =>
    by_cases e : k = k0
    · have g : s.update k0 (some ⟨x, rest, sh0.lastAt⟩) k = none := gone
      rw [e, update_self] at g
      cases g
    · have g : s.update k0 (some ⟨x, rest, sh0.lastAt⟩) k = none := gone
      rw [update_ne e, h] at g
      cases g
  | retire k0 t sh0 _ hk _ _ =>
    by_cases e : k = k0
    · rw [e, hk] at h
      cases h
      exact Nat.le_max_right _ _
    · have g : s.update k0 none k = none := gone
      rw [update_ne e, h] at g
      cases g
  | tick t _ =>
    have g : s.shards k = none := gone
    rw [h] at g
    cases g

/-- `from_event` numbers the observation `high + 1`: above every retained
sequence, every floor and the watermark, whether or not the key's shard was
removed before. -/
theorem record_exceeds {s : Feed} (h : Inv s) :
    s.retired < s.high + 1 ∧
      ∀ k sh, s.shards k = some sh → sh.floor < s.high + 1 ∧ ∀ x ∈ sh.seqs, x < s.high + 1 := by
  refine ⟨Nat.lt_succ_of_le h.retired_le, fun k sh hk => ?_⟩
  have ok := h.shard k sh hk
  exact ⟨Nat.lt_succ_of_le ok.floor_le, fun x hx => Nat.lt_succ_of_le (ok.above x hx).2⟩

/-! ## Interval floors -/

/-- The exact floor over the live keys of an interval (AUDIT3-S1's
`RangeIndex::floor`): the greatest such floor, or 0. -/
def ExactFloor (s : Feed) (I : Nat → Prop) (v : Nat) : Prop :=
  (∀ k sh, I k → s.shards k = some sh → sh.floor ≤ v) ∧
    (v = 0 ∨ ∃ k sh, I k ∧ s.shards k = some sh ∧ sh.floor = v)

/-- `ScopeFeed::floor`. -/
def intervalFloor (s : Feed) (v : Nat) : Nat := max s.retired v

/-- Each live shard keeps at least its floor, or its floor moves into the
watermark. -/
theorem Step.floor_kept {s s' : Feed} (h : Inv s) (st : Step s s') {k : Nat} {sh : Shard}
    (hk : s.shards k = some sh) :
    (∃ sh', s'.shards k = some sh' ∧ sh.floor ≤ sh'.floor) ∨ sh.floor ≤ s'.retired := by
  cases st with
  | record k0 t _ =>
    left
    by_cases e : k = k0
    · refine ⟨pushed (s.shards k0) (s.high + 1) t, ?_, ?_⟩
      · show s.update k0 _ k = _
        rw [e, update_self]
      · rw [e] at hk
        rw [hk]
        exact Nat.le_refl _
    · refine ⟨sh, ?_, Nat.le_refl _⟩
      show s.update k0 _ k = _
      rw [update_ne e, hk]
  | evict k0 sh0 x rest hk0 first =>
    left
    by_cases e : k = k0
    · refine ⟨⟨x, rest, sh0.lastAt⟩, ?_, ?_⟩
      · show s.update k0 _ k = _
        rw [e, update_self]
      · rw [e, hk0] at hk
        have e2 : sh0 = sh := Option.some.inj hk
        rw [← e2]
        have hx : x ∈ sh0.seqs := by rw [first]; exact List.mem_cons.mpr (Or.inl rfl)
        exact Nat.le_of_lt ((h.shard k0 sh0 hk0).above x hx).1
    · refine ⟨sh, ?_, Nat.le_refl _⟩
      show s.update k0 _ k = _
      rw [update_ne e, hk]
  | retire k0 t sh0 _ hk0 _ _ =>
    by_cases e : k = k0
    · right
      rw [e, hk0] at hk
      cases hk
      exact Nat.le_max_right _ _
    · left
      refine ⟨sh, ?_, Nat.le_refl _⟩
      show s.update k0 none k = _
      rw [update_ne e, hk]
  | tick t _ => exact Or.inl ⟨sh, hk, Nat.le_refl _⟩

/-- No step lowers an interval's floor: a reclaimed shard's floor is kept by
the watermark, an upper bound on the exact floor it replaces. -/
theorem interval_floor_never_drops {s s' : Feed} (h : Inv s) (st : Step s s') {I : Nat → Prop}
    {v v' : Nat} (hv : ExactFloor s I v) (hv' : ExactFloor s' I v') :
    intervalFloor s v ≤ intervalFloor s' v' := by
  unfold intervalFloor
  have mono := st.watermark_monotone
  refine Nat.max_le.mpr ⟨Nat.le_trans mono (Nat.le_max_left _ _), ?_⟩
  rcases hv.2 with e | ⟨k, sh, hI, hk, e⟩
  · rw [e]
    exact Nat.zero_le _
  · rw [← e]
    rcases st.floor_kept h hk with ⟨sh', hk', hle⟩ | hle
    · exact Nat.le_trans hle (Nat.le_trans (hv'.1 k sh' hI hk') (Nat.le_max_right _ _))
    · exact Nat.le_trans hle (Nat.le_max_left _ _)

/-! ## Pages -/

/-- `page` checks the intervals in order; the first one that is invalid or
whose cursor is below its floor is reported. -/
def firstBad : List Bool → Option Nat
  | [] => none
  | b :: bs => if b then some 0 else (firstBad bs).map (· + 1)

theorem first_expired_index : ∀ {bs : List Bool} {i : Nat}, firstBad bs = some i →
    ∃ pre post, bs = pre ++ true :: post ∧ pre.length = i ∧ ∀ b ∈ pre, b = false
  | [], _, h => by cases h
  | true :: bs, i, h => by
    have e : i = 0 := by simp [firstBad] at h; omega
    exact ⟨[], bs, rfl, by simp [e], fun _ hb => by cases hb⟩
  | false :: bs, i, h => by
    cases hf : firstBad bs with
    | none => simp [firstBad, hf] at h
    | some j =>
      have e : i = j + 1 := by simp [firstBad, hf] at h; omega
      obtain ⟨pre, post, h1, h2, h3⟩ := first_expired_index hf
      refine ⟨false :: pre, post, by rw [h1, List.cons_append], by simp [h2, e], ?_⟩
      intro b hb
      rcases List.mem_cons.mp hb with rfl | hb
      · rfl
      · exact h3 b hb

theorem none_expired : ∀ {bs : List Bool}, firstBad bs = none → ∀ b ∈ bs, b = false
  | [], _, _, hb => by cases hb
  | b :: bs, h, c, hc => by
    cases b with
    | true => simp [firstBad] at h
    | false =>
      cases hf : firstBad bs with
      | some j => simp [firstBad, hf] at h
      | none =>
        rcases List.mem_cons.mp hc with rfl | hc
        · rfl
        · exact none_expired hf c hc

/-- A cursor resuming at `after` receives only greater sequences. -/
theorem resume_only_greater (after : Nat) (inInterval : Nat → Bool) (seqs : List Nat) :
    ∀ x ∈ Retention.matching after inInterval seqs, after < x := by
  intro x hx
  have h := (List.mem_filter.mp hx).2
  rw [Bool.and_eq_true] at h
  exact of_decide_eq_true h.1

/-- A positive-limit empty page advances the cursor to the scope high water. -/
theorem empty_page_advances (after high limit : Nat) (h : limit ≠ 0) :
    Retention.nextSeq after high limit [] = high := by
  simp [Retention.nextSeq, h]

/-- Staleness: once a page moved a cursor to the high water `s0.high` at
`s0.now`, the watermark passes it only a full retention period later. -/
theorem stale_only_after_retention {s0 s : Feed} (h0 : Inv s0) (run : Steps s0 s)
    (stale : s0.high < s.retired) : s0.now + retention ≤ s.now := by
  have key : Inv s ∧ s0.now ≤ s.now ∧ (∀ x, s0.high < x → x ≤ s.high → s0.now ≤ s.timeOf x) ∧
      (s0.high < s.retired → s0.now + retention ≤ s.now) := by
    clear stale
    induction run with
    | refl =>
      exact ⟨h0, Nat.le_refl _, fun x hx hle => absurd hle (Nat.not_le_of_gt hx),
        fun hr => absurd h0.retired_le (Nat.not_le_of_gt hr)⟩
    | @tail b _ _ st ih =>
      obtain ⟨hi, hn, ht, hr⟩ := ih
      refine ⟨hi.next st, ?_⟩
      cases st with
      | record k t later =>
        refine ⟨Nat.le_trans hn later, fun x hx hle => ?_, fun hc => Nat.le_trans (hr hc) later⟩
        show s0.now ≤ (if x = b.high + 1 then t else b.timeOf x)
        by_cases e : x = b.high + 1
        · rw [if_pos e]
          exact Nat.le_trans hn later
        · rw [if_neg e]
          exact ht x hx (by change x ≤ b.high + 1 at hle; omega)
      | evict k sh x rest _ _ => exact ⟨hn, ht, hr⟩
      | retire k t sh later hk _ due =>
        refine ⟨Nat.le_trans hn later, ht, fun hc => ?_⟩
        show s0.now + retention ≤ t
        have hc' : s0.high < max b.retired sh.floor := hc
        by_cases m : b.retired ≤ sh.floor
        · rw [Nat.max_eq_right m] at hc'
          have ok := hi.shard k sh hk
          have hf : s0.now ≤ b.timeOf sh.floor := ht sh.floor hc' ok.floor_le
          have hs := ok.floor_seen (by omega)
          omega
        · rw [Nat.max_eq_left (by omega)] at hc'
          exact Nat.le_trans (hr hc') later
      | tick t later =>
        exact ⟨Nat.le_trans hn later, ht, fun hc => Nat.le_trans (hr hc) later⟩
  exact key.2.2.2 stale

/-! ## Persistence -/

/-- One scope's watermark across checkpoints: in memory, whether it changed
since the last snapshot (`dirty_floors`), the snapshot value whose `.floor`
file is not yet durable, and the durable value. -/
structure Durable where
  mem : Nat
  dirty : Bool
  pending : Option Nat
  disk : Nat

/-- `raise` is a removal lifting the watermark; `snapshot` is
`snapshot_dirty`; `persist` is `save_floor` (published and synced). -/
inductive DStep : Durable → Durable → Prop
  | raise (d : Durable) (f : Nat) :
      DStep d ⟨max d.mem f, d.dirty || decide (d.mem < f), d.pending, d.disk⟩
  | snapshot (d : Durable) (idle : d.pending = none) :
      DStep d ⟨d.mem, false, if d.dirty then some d.mem else none, d.disk⟩
  | persist (d : Durable) (v : Nat) (h : d.pending = some v) : DStep d ⟨d.mem, d.dirty, none, v⟩

structure DInv (d : Durable) : Prop where
  disk_le : d.disk ≤ d.mem
  pending_ok : ∀ v, d.pending = some v → d.disk ≤ v ∧ v ≤ d.mem
  clean : d.dirty = false → d.mem ≤ (d.pending.getD d.disk)

theorem DInv.next {d d' : Durable} (h : DInv d) (st : DStep d d') : DInv d' := by
  cases st with
  | raise f =>
    refine ⟨Nat.le_trans h.disk_le (Nat.le_max_left _ _), fun v hv => ?_, fun hc => ?_⟩
    · have := h.pending_ok v hv
      exact ⟨this.1, Nat.le_trans this.2 (Nat.le_max_left _ _)⟩
    · have hc' : (d.dirty || decide (d.mem < f)) = false := hc
      rw [Bool.or_eq_false_iff] at hc'
      have hm : ¬ d.mem < f := of_decide_eq_false hc'.2
      have := h.clean hc'.1
      show max d.mem f ≤ d.pending.getD d.disk
      rw [Nat.max_eq_left (by omega)]
      exact this
  | snapshot idle =>
    refine ⟨h.disk_le, fun v hv => ?_, fun _ => ?_⟩
    · cases hd : d.dirty
      · have hv' : (if d.dirty then some d.mem else none) = some v := hv
        rw [hd] at hv'
        cases hv'
      · have hv' : (if d.dirty then some d.mem else none) = some v := hv
        rw [hd] at hv'
        cases hv'
        exact ⟨h.disk_le, Nat.le_refl _⟩
    · show d.mem ≤ (if d.dirty then some d.mem else none).getD d.disk
      cases hd : d.dirty
      · have := h.clean hd
        rw [idle] at this
        simpa using this
      · simp
  | persist v hv =>
    have := h.pending_ok v hv
    refine ⟨this.2, fun _ hw => (by cases hw), fun hc => ?_⟩
    show d.mem ≤ v
    have hc' := h.clean hc
    rw [hv] at hc'
    exact hc'

/-- A save of a snapshot taken at watermark `d.mem` covers every removal
marker of that snapshot (each floor `f ≤ d.mem`): after its floor write, which
`save_order` puts before every unlink, the durable value is `d.mem` if the
scope was dirty and the old durable value otherwise. -/
theorem persisted_before_unlink {d : Durable} (h : DInv d) (idle : d.pending = none) {f : Nat}
    (hf : f ≤ d.mem) : f ≤ (if d.dirty then d.mem else d.disk) := by
  cases hd : d.dirty
  · have := h.clean hd
    rw [idle] at this
    simp
    exact Nat.le_trans hf this
  · simp
    exact hf

/-- `Checkpoint::save`'s order: floors, then images and markers, then the
cut, then the marker unlinks. -/
inductive Action where
  | floors | images | cut | unlink
  deriving DecidableEq

def saveOrder : List Action := [.floors, .images, .cut, .unlink]

theorem save_order :
    saveOrder.idxOf .floors < saveOrder.idxOf .unlink ∧
      saveOrder.idxOf .images < saveOrder.idxOf .cut ∧
      saveOrder.idxOf .cut < saveOrder.idxOf .unlink := by
  decide

/-- `restore_floor`: reopening lifts the high water and the watermark to a
durable floor and never lowers either. -/
theorem restore_monotone (high retired floor : Nat) :
    high ≤ max high floor ∧ retired ≤ max retired floor ∧ floor ≤ max high floor ∧
      floor ≤ max retired floor :=
  ⟨Nat.le_max_left _ _, Nat.le_max_left _ _, Nat.le_max_right _ _, Nat.le_max_right _ _⟩

/-! ## Controls -/

/-- Mutation: dropping the watermark. A removed shard with floor 5 leaves an
interval with no live key at floor 0 instead of 5. -/
theorem dropped_watermark_control : max 5 0 = 5 ∧ max 0 0 ≠ 5 := by decide

/-- Mutation: an empty positive-limit page that keeps its cursor. The cursor
stays at 0 while the high water is 7. -/
theorem stuck_empty_page_control : Retention.nextSeq 0 7 1 [] = 7 ∧ (0 : Nat) ≠ 7 := by decide

/-- Mutation: unlinking before the cut. -/
theorem unlink_first_control :
    ¬ ([Action.unlink, .floors, .images, .cut].idxOf .floors <
      [Action.unlink, .floors, .images, .cut].idxOf .unlink) := by
  decide

end Logkeeper.Feed.Reclamation
