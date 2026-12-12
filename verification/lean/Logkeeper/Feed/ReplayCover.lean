import Logkeeper.Feed.FirstLimit

/-!
AUDIT4-B6-replay: the `covered` map of `advance_checkpoint::load` in
`keeper/src/store/advance_checkpoint.rs`, its use as `Cuts::advances` by
`wal::replay` in `keeper/src/store/wal.rs`, and `ScopeFeed::select` in
`keeper/src/advances.rs`.

`load` reads the advance checkpoint directory. A `.floor` file restores a scope
watermark and never enters `covered`. A `.snap` file is a live image or a
removal marker of one shard key; its name must be the key's own name, so a
directory holds at most one per key (`oneFile`). When its generation is above
the manifest cut it enters `covered` under its own key; a marker at or below
the cut is unlinked. `wal::replay` skips a frame of key `k` at generation `g`
exactly when `covered[k] >= g` (`advance_covered`).

`covered_iff_own_image`: a frame is skipped exactly when its own key has an
image or marker above the cut at or after the frame's generation; a floor
file, another key's file, or a file at or below the cut never skips it
(`floor_never_covers`, `other_key_never_covers`, `stale_never_covers`).
`covered_matches_restart` is the skip rule `Feed.Restart.replayed` assumes, with
the key's image cut `imageCut`. `select` loads a payload for each sequence
`RangeIndex::first` returns, and nothing for `limit == 0`
(`zero_limit_loads_nothing`); since ed7c9d5e `first` alone returns nothing for
`limit == 0` (`zero_limit_first_loads_nothing`), and only without both guards
would it load (`missing_guard_control`). A removal marker is restored, lifting its scope
watermark, only above the cut (`restored_sound`, `stale_never_restored`); restoring
a stale marker is `stale_marker_control`.
-/

namespace Logkeeper.Feed.ReplayCover

/-- A file in the advance checkpoint directory. -/
inductive File (S K : Type) where
  | floor (scope : S) (value : Nat)
  | snap (key : K) (gen : Nat) (removed : Bool)

section Cover

variable {S K : Type} [DecidableEq K]

/-- `covered.get(&k)` after `advance_checkpoint::load`. -/
def coverOf (cut : Nat) (k : K) : List (File S K) → Option Nat
  | [] => none
  | .floor _ _ :: fs => coverOf cut k fs
  | .snap key gen _ :: fs => if key = k ∧ cut < gen then some gen else coverOf cut k fs

/-- `advance_covered` for a frame of key `k` at WAL generation `g`. -/
def covered (cut : Nat) (k : K) (fs : List (File S K)) (g : Nat) : Bool :=
  (coverOf cut k fs).any (fun a => decide (g ≤ a))

/-- The image cut `Feed.Restart` assigns the key: its own image or marker above
the manifest cut, else the manifest cut. -/
def imageCut (cut : Nat) (k : K) (fs : List (File S K)) : Nat := (coverOf cut k fs).getD cut

theorem floor_never_covers (cut : Nat) (k : K) (s : S) (v : Nat) (fs : List (File S K)) :
    coverOf cut k (.floor s v :: fs) = coverOf cut k fs := rfl

theorem other_key_never_covers (cut : Nat) (k : K) {key : K} (ne : key ≠ k) (gen : Nat) (r : Bool)
    (fs : List (File S K)) : coverOf cut k (.snap key gen r :: fs) = coverOf cut k fs :=
  if_neg (fun h => ne h.1)

theorem stale_never_covers (cut : Nat) (k : K) {gen : Nat} (stale : gen ≤ cut) (key : K) (r : Bool)
    (fs : List (File S K)) : coverOf cut k (.snap key gen r :: fs) = coverOf cut k fs :=
  if_neg (fun h => Nat.not_lt.mpr stale h.2)

/-- Every cover comes from the key's own image or marker above the cut. -/
theorem cover_sound (cut : Nat) (k : K) {a : Nat} :
    ∀ fs : List (File S K), coverOf cut k fs = some a →
      (∃ removed, File.snap k a removed ∈ fs) ∧ cut < a
  | [], h => by
    have absent : (none : Option Nat) = some a := h
    cases absent
  | .floor s v :: fs, h => by
    obtain ⟨⟨r, mem⟩, lt⟩ := cover_sound cut k fs h
    exact ⟨⟨r, List.mem_cons.mpr (Or.inr mem)⟩, lt⟩
  | .snap key gen removed :: fs, h => by
    by_cases own : key = k ∧ cut < gen
    · have e : coverOf cut k (.snap key gen removed :: fs) = some gen := if_pos own
      rw [e] at h
      have same : gen = a := Option.some.inj h
      subst same
      refine ⟨⟨removed, ?_⟩, own.2⟩
      rw [own.1]
      exact List.mem_cons.mpr (Or.inl rfl)
    · have e : coverOf cut k (.snap key gen removed :: fs) = coverOf cut k fs := if_neg own
      rw [e] at h
      obtain ⟨⟨r, mem⟩, lt⟩ := cover_sound cut k fs h
      exact ⟨⟨r, List.mem_cons.mpr (Or.inr mem)⟩, lt⟩

/-- The key's own file above the cut is its cover. -/
theorem cover_complete (cut : Nat) (k : K) {a : Nat} {r : Bool} (above : cut < a) :
    ∀ fs : List (File S K), File.snap k a r ∈ fs →
      (∀ a' r', File.snap k a' r' ∈ fs → a' = a) → coverOf cut k fs = some a
  | [], mem, _ => by simp at mem
  | .floor s v :: fs, mem, oneFile => by
    have mem' : File.snap k a r ∈ fs := by
      rcases List.mem_cons.mp mem with eq | inRest
      · cases eq
      · exact inRest
    exact cover_complete cut k above fs mem'
      (fun a' r' m => oneFile a' r' (List.mem_cons.mpr (Or.inr m)))
  | .snap key gen removed :: fs, mem, oneFile => by
    by_cases own : key = k ∧ cut < gen
    · have e : coverOf cut k (.snap key gen removed :: fs) = some gen := if_pos own
      rw [e]
      have same : gen = a := oneFile gen removed (by
        rw [own.1]
        exact List.mem_cons.mpr (Or.inl rfl))
      rw [same]
    · have e : coverOf cut k (.snap key gen removed :: fs) = coverOf cut k fs := if_neg own
      rw [e]
      rcases List.mem_cons.mp mem with eq | inRest
      · injection eq with hk ha _
        exact (own ⟨hk.symm, by rw [← ha]; exact above⟩).elim
      · exact cover_complete cut k above fs inRest
          (fun a' r' m => oneFile a' r' (List.mem_cons.mpr (Or.inr m)))

/-- Replay skips a frame exactly through its own key's image or marker. -/
theorem covered_iff_own_image (cut : Nat) (k : K) (fs : List (File S K)) (g : Nat)
    (oneFile : ∀ a a' r r', File.snap k a r ∈ fs → File.snap k a' r' ∈ fs → a' = a) :
    covered cut k fs g = true ↔ ∃ a r, File.snap k a r ∈ fs ∧ cut < a ∧ g ≤ a := by
  constructor
  · intro h
    unfold covered at h
    cases hc : coverOf cut k fs with
    | none =>
      rw [hc] at h
      have never : false = true := h
      cases never
    | some a =>
      rw [hc] at h
      obtain ⟨⟨r, mem⟩, lt⟩ := cover_sound cut k fs hc
      exact ⟨a, r, mem, lt, of_decide_eq_true h⟩
  · rintro ⟨a, r, mem, lt, le⟩
    unfold covered
    rw [cover_complete cut k lt fs mem (fun a' r' m => oneFile a a' r r' mem m)]
    exact decide_eq_true le

/-- The skip rule of `Feed.Restart.replayed`, with the key's own image cut. -/
theorem covered_matches_restart (cut : Nat) (k : K) (fs : List (File S K)) (g : Nat) :
    covered cut k fs g = true ↔ (cut < imageCut cut k fs ∧ g ≤ imageCut cut k fs) := by
  unfold covered imageCut
  cases hc : coverOf cut k fs with
  | none =>
    show false = true ↔ cut < cut ∧ g ≤ cut
    exact ⟨fun h => (by cases h), fun h => absurd h.1 (Nat.lt_irrefl cut)⟩
  | some a =>
    have lt := (cover_sound cut k fs hc).2
    show decide (g ≤ a) = true ↔ cut < a ∧ g ≤ a
    exact ⟨fun h => ⟨lt, of_decide_eq_true h⟩, fun h => decide_eq_true h.2⟩

/-- The `feed.restore_removed` calls of `advance_checkpoint::load`, as (key, generation): a
removal marker is restored, lifting its scope's retirement watermark to the marker's floor, only
above the manifest cut; a marker at or below the cut is unlinked instead. -/
def restoredOf (cut : Nat) : List (File S K) → List (K × Nat)
  | [] => []
  | .floor _ _ :: fs => restoredOf cut fs
  | .snap key gen removed :: fs =>
    if removed = true ∧ cut < gen then (key, gen) :: restoredOf cut fs else restoredOf cut fs

theorem stale_marker_restores_nothing (cut : Nat) {gen : Nat} (stale : gen ≤ cut) (key : K)
    (r : Bool) (fs : List (File S K)) :
    restoredOf cut (.snap key gen r :: fs) = restoredOf cut fs :=
  if_neg (fun h => Nat.not_lt.mpr stale h.2)

/-- Every restored marker is a removal marker in the directory above the manifest cut. -/
theorem restored_sound (cut : Nat) (k : K) (a : Nat) :
    ∀ fs : List (File S K), (k, a) ∈ restoredOf cut fs → File.snap k a true ∈ fs ∧ cut < a
  | [], h => by simp [restoredOf] at h
  | .floor s v :: fs, h => by
    obtain ⟨mem, lt⟩ := restored_sound cut k a fs h
    exact ⟨List.mem_cons.mpr (Or.inr mem), lt⟩
  | .snap key gen removed :: fs, h => by
    by_cases c : removed = true ∧ cut < gen
    · have e : restoredOf cut (.snap key gen removed :: fs) = (key, gen) :: restoredOf cut fs :=
        if_pos c
      rw [e] at h
      rcases List.mem_cons.mp h with eq | inRest
      · injection eq with hk ha
        obtain ⟨hr, lt⟩ := c
        subst hk
        subst ha
        subst hr
        exact ⟨List.mem_cons.mpr (Or.inl rfl), lt⟩
      · obtain ⟨mem, lt⟩ := restored_sound cut k a fs inRest
        exact ⟨List.mem_cons.mpr (Or.inr mem), lt⟩
    · have e : restoredOf cut (.snap key gen removed :: fs) = restoredOf cut fs := if_neg c
      rw [e] at h
      obtain ⟨mem, lt⟩ := restored_sound cut k a fs h
      exact ⟨List.mem_cons.mpr (Or.inr mem), lt⟩

/-- No marker at or below the cut is restored, so a stale file never lifts a watermark. -/
theorem stale_never_restored (cut : Nat) (k : K) {a : Nat} (stale : a ≤ cut)
    (fs : List (File S K)) : (k, a) ∉ restoredOf cut fs :=
  fun h => Nat.not_lt.mpr stale (restored_sound cut k a fs h).2

end Cover

/-! ## Control for stale markers -/

/-- Control: restore every removal marker, as if a marker at or below the cut were not
unlinked. -/
def restoreAll {S K : Type} : List (File S K) → List (K × Nat)
  | [] => []
  | .floor _ _ :: fs => restoreAll fs
  | .snap key gen removed :: fs => if removed = true then (key, gen) :: restoreAll fs else restoreAll fs

/-- A marker of key 7 at generation 1 below the manifest cut 2 restores nothing; restoring it
anyway would lift the scope watermark from a stale file. -/
theorem stale_marker_control :
    restoredOf 2 ([.snap 7 1 true] : List (File Nat Nat)) = [] ∧
      restoreAll ([.snap 7 1 true] : List (File Nat Nat)) = [(7, 1)] :=
  ⟨rfl, rfl⟩

/-! ## Zero-limit polls -/

/-- `ScopeFeed::select`: the sequences whose payloads it loads. -/
def selectLoads (limit after high : Nat) (nodes : List (List Nat)) : List Nat :=
  if limit = 0 ∨ after = high then [] else FirstLimit.rangeFirst limit after nodes

theorem zero_limit_loads_nothing (after high : Nat) (nodes : List (List Nat)) :
    selectLoads 0 after high nodes = [] :=
  if_pos (Or.inl rfl)

/-- Since ed7c9d5e `first` is empty for `limit = 0` on its own, so a zero-limit
poll loads nothing even without `select`'s guard. -/
theorem zero_limit_first_loads_nothing (after : Nat) (nodes : List (List Nat)) :
    FirstLimit.rangeFirst 0 after nodes = [] :=
  FirstLimit.first_zero after nodes

/-- Control: without the `limit == 0` guard and with the loop before ed7c9d5e,
`select` loads every visited sequence. -/
def selectWithoutGuard (limit after : Nat) (nodes : List (List Nat)) : List Nat :=
  FirstLimit.rangeFirstOld limit after nodes

theorem missing_guard_control : selectWithoutGuard 0 0 [[1, 2]] = [1, 2] :=
  FirstLimit.old_loop_controls.2.2.2

/-! ## Controls for the cover key -/

/-- Control: keying `covered` by scope instead of shard key. -/
def coverByScope (cut scope : Nat) : List (File Nat (Nat × Nat)) → Option Nat
  | [] => none
  | .floor _ _ :: fs => coverByScope cut scope fs
  | .snap key gen _ :: fs => if key.1 = scope ∧ cut < gen then some gen else coverByScope cut scope fs

/-- Key `(1, 3)`'s image at generation 5 does not cover key `(1, 2)` of the same
scope; keyed by scope it would skip that key's frames up to generation 5. -/
theorem scope_cover_control :
    coverOf 0 ((1, 2) : Nat × Nat) ([.snap (1, 3) 5 false] : List (File Nat (Nat × Nat))) = none ∧
      coverByScope 0 1 [.snap (1, 3) 5 false] = some 5 :=
  ⟨rfl, rfl⟩

end Logkeeper.Feed.ReplayCover
