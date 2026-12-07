import Logkeeper.Feed.Retention

/-!
AUDIT3-S1-restart: `Checkpoint::{load, save}` and `read_cut` in
`keeper/src/store/checkpoint.rs`, `advance_checkpoint::load`, `Wal::open_with_sync`
and `wal::replay` in `keeper/src/store/wal.rs`, and `Change::apply` in
`keeper/src/store/change.rs`.

The feed generation. `read_cut` restores the generation the manifest stored
(`set_generation`). Without a manifest, an image (`require_manifest`) or a
WAL segment refuses the reopen; only an empty directory draws a fresh
generation (`AdvanceFeed::fresh`), and the manifest holding it is saved before
the first WAL segment is created. Every later manifest is written by
`Checkpoint::save` with the in-memory generation, so the stored generation never
changes (`restart_keeps_generation`).

Replay at mixed cuts. One checkpoint is in flight at a time, so after a crash
the manifest has cut `c` and every image above `c` comes from the in-flight
checkpoint. `start_checkpoint` rotates the WAL before capturing state, so an
image at cut `a` holds exactly its key's frames up to `a`, plus unlogged
maintenance evictions; a key with a frame after its image is dirty and is
imaged by the next checkpoint, so a key whose image is at or below `c` has no
frame in `(a, c]`. `wal::replay` reads the generations above `c` and records a
key's frame unless `advance_covered`: the key's own image cut, kept in
`Cuts::advances` only above `c`, is at least the frame's generation. The slot
cut decides only `Replay::SlotCovered` (Feed/Retention.early_slot_snapshot_does_not_skip_feed).
`replay_selects`: the reopened feed of a key replays exactly its frames after
its own image cut.

Shard state. The retention budget is the count limit of `Retention.Window`.
`record_at` is `Window.record` and an unlogged maintenance eviction pops the
oldest entry into the floor. `Behind a b` says `b` is `a` with more of the
oldest entries evicted: equal high water, so no sequence is lost or reused,
a floor at least as high, and the retained entries a suffix. A reopened shard
is `Behind` the live shard at the crash (`window_reopen_behind_live`), and a
clean reopen from the previous manifest is `Behind` the reopen at mixed cuts
(`window_clean_behind_reopen`): an in-flight image adds only evictions.
-/

namespace Logkeeper.Feed.Restart

open Logkeeper.Feed.Retention (Window)

/-! ## The feed generation -/

structure Disk where
  /-- The generation in the manifest, if a manifest exists. -/
  manifest : Option Nat
  /-- Some WAL segment exists. -/
  wal : Bool
  /-- Some slot or advance image exists. -/
  images : Bool

/-- The generation `Wal::open_with_sync` leaves in the feed, and the disk after
it, or `none` for a refused reopen. -/
def reopen (d : Disk) (fresh : Nat) : Option (Nat × Disk) :=
  match d.manifest with
  | some g => some (g, d)
  | none =>
    if d.wal = true ∨ d.images = true then none
    else some (fresh, { d with manifest := some fresh, wal := true })

/-- The writes of a running keeper whose feed holds generation `g`: WAL
frames, images and manifests, each written with the in-memory generation. -/
inductive Write (g : Nat) : Disk → Disk → Prop
  | frame (d : Disk) : Write g d { d with wal := true }
  | image (d : Disk) : Write g d { d with images := true }
  | manifest (d : Disk) : Write g d { d with manifest := some g }

/-- Any prefix of those writes: a crash can stop at every point. -/
inductive Writes (g : Nat) : Disk → Disk → Prop
  | stay (d : Disk) : Writes g d d
  | step (d d' d'' : Disk) : Write g d d' → Writes g d' d'' → Writes g d d''

theorem write_keeps {g : Nat} {d d' : Disk} (w : Write g d d') (h : d.manifest = some g) :
    d'.manifest = some g := by
  cases w with
  | frame => exact h
  | image => exact h
  | manifest => rfl

theorem writes_keep {g : Nat} {d d' : Disk} (ws : Writes g d d') :
    d.manifest = some g → d'.manifest = some g := by
  induction ws with
  | stay => exact id
  | step _ _ _ w _ ih => exact fun h => ih (write_keeps w h)

theorem reopen_restores {d : Disk} {g : Nat} (h : d.manifest = some g) (fresh : Nat) :
    reopen d fresh = some (g, d) := by
  rcases d with ⟨manifest, wal, images⟩
  have stored : manifest = some g := h
  subst stored
  rfl

theorem reopen_publishes {d d' : Disk} {fresh g : Nat} (h : reopen d fresh = some (g, d')) :
    d'.manifest = some g := by
  rcases d with ⟨_ | stored, wal, images⟩
  · by_cases occupied : wal = true ∨ images = true
    · have refused : reopen ⟨none, wal, images⟩ fresh = none := if_pos occupied
      rw [refused] at h
      cases h
    · have drawn : reopen ⟨none, wal, images⟩ fresh = some (fresh, ⟨some fresh, true, images⟩) :=
        if_neg occupied
      rw [drawn] at h
      cases h
      rfl
  · have restored : reopen ⟨some stored, wal, images⟩ fresh = some (stored, ⟨some stored, wal, images⟩) :=
      rfl
    rw [restored] at h
    cases h
    rfl

/-- Without a manifest, an image or a WAL segment refuses the reopen. -/
theorem reopen_refuses_orphans {d : Disk} (none' : d.manifest = none)
    (occupied : d.wal = true ∨ d.images = true) (fresh : Nat) : reopen d fresh = none := by
  rcases d with ⟨manifest, wal, images⟩
  have absent : manifest = none := none'
  subst absent
  exact if_pos occupied

/-- Every reopen after any crash point restores the generation of the first. -/
theorem restart_keeps_generation {d0 d1 d2 : Disk} {fresh fresh' g : Nat}
    (opened : reopen d0 fresh = some (g, d1)) (ws : Writes g d1 d2) :
    reopen d2 fresh' = some (g, d2) :=
  reopen_restores (writes_keep ws (reopen_publishes opened)) fresh'

/-- Control: dropping `set_generation` reopens with a fresh generation, so every
cursor of the stored generation expires. -/
def reopenWithoutRestore (d : Disk) (fresh : Nat) : Option (Nat × Disk) :=
  match d.manifest with
  | some _ => some (fresh, d)
  | none => reopen d fresh

theorem dropping_restore_control :
    (reopenWithoutRestore ⟨some 1, true, false⟩ 2).map Prod.fst = some 2 ∧
      (reopen ⟨some 1, true, false⟩ 2).map Prod.fst = some 1 :=
  ⟨rfl, rfl⟩

/-! ## Which frames replay -/

/-- One `Change::Advance` frame: its WAL generation, its shard key and its entry. -/
structure Frame (K E : Type) where
  gen : Nat
  key : K
  entry : E

section Frames

variable {K E : Type} [DecidableEq K]

/-- The WAL generations `cut + 1 ..= last` that `Wal::open_with_sync` reads. -/
def onDisk (c : Nat) : List (Frame K E) → List (Frame K E)
  | [] => []
  | f :: fs => if c < f.gen then f :: onDisk c fs else onDisk c fs

/-- The entries `wal::replay` records for key `k`, whose image cut is `a`:
`advance_covered` holds when `a` is in `Cuts::advances` (`c < a`) and the
frame's generation is at most `a`. -/
def replayed (c a : Nat) (k : K) : List (Frame K E) → List E
  | [] => []
  | f :: fs =>
    if f.key = k ∧ ¬ (c < a ∧ f.gen ≤ a) then f.entry :: replayed c a k fs else replayed c a k fs

/-- The key's frames after generation `a`, in WAL order. -/
def after (a : Nat) (k : K) : List (Frame K E) → List E
  | [] => []
  | f :: fs => if f.key = k ∧ a < f.gen then f.entry :: after a k fs else after a k fs

theorem onDisk_pos {c : Nat} {f : Frame K E} {fs : List (Frame K E)} (h : c < f.gen) :
    onDisk c (f :: fs) = f :: onDisk c fs := if_pos h

theorem onDisk_neg {c : Nat} {f : Frame K E} {fs : List (Frame K E)} (h : ¬ c < f.gen) :
    onDisk c (f :: fs) = onDisk c fs := if_neg h

theorem replayed_pos {c a : Nat} {k : K} {f : Frame K E} {fs : List (Frame K E)}
    (h : f.key = k ∧ ¬ (c < a ∧ f.gen ≤ a)) : replayed c a k (f :: fs) = f.entry :: replayed c a k fs :=
  if_pos h

theorem replayed_neg {c a : Nat} {k : K} {f : Frame K E} {fs : List (Frame K E)}
    (h : ¬ (f.key = k ∧ ¬ (c < a ∧ f.gen ≤ a))) : replayed c a k (f :: fs) = replayed c a k fs :=
  if_neg h

theorem after_pos {a : Nat} {k : K} {f : Frame K E} {fs : List (Frame K E)}
    (h : f.key = k ∧ a < f.gen) : after a k (f :: fs) = f.entry :: after a k fs := if_pos h

theorem after_neg {a : Nat} {k : K} {f : Frame K E} {fs : List (Frame K E)}
    (h : ¬ (f.key = k ∧ a < f.gen)) : after a k (f :: fs) = after a k fs := if_neg h

/-- Replay records exactly the key's frames after its own image cut. `noGap`
is the dirtiness invariant for an image at or below the manifest cut. -/
theorem replay_selects (c a : Nat) (k : K) (log : List (Frame K E))
    (noGap : a ≤ c → ∀ f ∈ log, f.key = k → a < f.gen → c < f.gen) :
    replayed c a k (onDisk c log) = after a k log := by
  induction log with
  | nil => rfl
  | cons f fs ih =>
    have noGap' : a ≤ c → ∀ g ∈ fs, g.key = k → a < g.gen → c < g.gen :=
      fun le g mem => noGap le g (List.mem_cons.mpr (Or.inr mem))
    by_cases disk : c < f.gen
    · rw [onDisk_pos disk]
      by_cases mine : f.key = k ∧ a < f.gen
      · have keep : f.key = k ∧ ¬ (c < a ∧ f.gen ≤ a) :=
          ⟨mine.1, fun h => Nat.lt_irrefl _ (Nat.lt_of_lt_of_le mine.2 h.2)⟩
        rw [replayed_pos keep, after_pos mine, ih noGap']
      · have dropped : ¬ (f.key = k ∧ ¬ (c < a ∧ f.gen ≤ a)) := by
          rintro ⟨key, uncovered⟩
          apply mine
          refine ⟨key, ?_⟩
          by_cases ca : c < a
          · rcases Nat.lt_or_ge a f.gen with lt | ge
            · exact lt
            · exact (uncovered ⟨ca, ge⟩).elim
          · omega
        rw [replayed_neg dropped, after_neg mine, ih noGap']
    · have notMine : ¬ (f.key = k ∧ a < f.gen) := by
        rintro ⟨key, lt⟩
        exact disk (noGap (by omega) f (List.mem_cons.mpr (Or.inl rfl)) key lt)
      rw [onDisk_neg disk, after_neg notMine, ih noGap']

/-- Control: ignoring the key's image replays a frame it already holds. -/
def replayedIgnoringImage (k : K) : List (Frame K E) → List E
  | [] => []
  | f :: fs => if f.key = k then f.entry :: replayedIgnoringImage k fs else replayedIgnoringImage k fs

/-- Control: covering by the slot cut `s` instead of the key's image cut. -/
def replayedBySlot (c s : Nat) (k : K) : List (Frame K E) → List E
  | [] => []
  | f :: fs =>
    if f.key = k ∧ ¬ (c < s ∧ f.gen ≤ s) then f.entry :: replayedBySlot c s k fs
    else replayedBySlot c s k fs

end Frames

/-- An image of key 0 at cut 1 above manifest cut 0 already holds the frame at
generation 1; ignoring it records the entry twice. A slot image at cut 2 for
a key whose own image is not above the manifest cut 1 would skip its frame at
generation 2. -/
theorem covered_frame_controls :
    after 1 0 [(⟨1, 0, 5⟩ : Frame Nat Nat)] = [] ∧
      replayedIgnoringImage 0 (onDisk 0 [(⟨1, 0, 5⟩ : Frame Nat Nat)]) = [5] ∧
      replayed 1 0 0 (onDisk 1 [(⟨2, 0, 5⟩ : Frame Nat Nat)]) = [5] ∧
      replayedBySlot 1 2 0 (onDisk 1 [(⟨2, 0, 5⟩ : Frame Nat Nat)]) = [] :=
  ⟨rfl, rfl, rfl, rfl⟩

/-! ## A key's state: frames and unlogged evictions -/

inductive Op (E : Type) where
  | frame (e : E)
  | evict

section Simulation

variable {σ E : Type}

/-- The live history of one key: logged frames and unlogged maintenance. -/
def run (record : σ → E → σ) (ev : σ → σ) : σ → List (Op E) → σ
  | s, [] => s
  | s, .frame e :: ops => run record ev (record s e) ops
  | s, .evict :: ops => run record ev (ev s) ops

def frames : List (Op E) → List E
  | [] => []
  | .frame e :: ops => e :: frames ops
  | .evict :: ops => frames ops

theorem run_append (record : σ → E → σ) (ev : σ → σ) :
    ∀ (s : σ) (pre post : List (Op E)),
      run record ev s (pre ++ post) = run record ev (run record ev s pre) post
  | _, [], _ => rfl
  | s, .frame e :: pre, post => run_append record ev (record s e) pre post
  | s, .evict :: pre, post => run_append record ev (ev s) pre post

/-- Replaying only the frames stays `Le`-behind the live history. -/
theorem simulate (record : σ → E → σ) (ev : σ → σ) (Le : σ → σ → Prop)
    (mono : ∀ x y e, Le x y → Le (record x e) (record y e)) (absorb : ∀ x y, Le x y → Le x (ev y)) :
    ∀ (ops : List (Op E)) (x y : σ), Le x y → Le ((frames ops).foldl record x) (run record ev y ops)
  | [], _, _, h => h
  | .frame e :: ops, x, y, h => simulate record ev Le mono absorb ops (record x e) (record y e) (mono x y e h)
  | .evict :: ops, x, y, h => simulate record ev Le mono absorb ops x (ev y) (absorb x y h)

theorem fold_mono (record : σ → E → σ) (Le : σ → σ → Prop)
    (mono : ∀ x y e, Le x y → Le (record x e) (record y e)) :
    ∀ (es : List E) (x y : σ), Le x y → Le (es.foldl record x) (es.foldl record y)
  | [], _, _, h => h
  | e :: es, x, y, h => fold_mono record Le mono es (record x e) (record y e) (mono x y e h)

end Simulation

section Reopen

variable {σ K E : Type} [DecidableEq K]

/-- The reopened key, its image taken after `pre` at cut `a` and replayed from
the WAL above the manifest cut `c`, is `Le`-behind the live key at the crash. -/
theorem reopened_behind_live (record : σ → E → σ) (ev : σ → σ) (Le : σ → σ → Prop)
    (reflexive : ∀ x, Le x x) (mono : ∀ x y e, Le x y → Le (record x e) (record y e))
    (absorb : ∀ x y, Le x y → Le x (ev y))
    (base : σ) (pre post : List (Op E)) (c a : Nat) (k : K) (log : List (Frame K E))
    (snapshot : frames post = after a k log)
    (noGap : a ≤ c → ∀ f ∈ log, f.key = k → a < f.gen → c < f.gen) :
    Le ((replayed c a k (onDisk c log)).foldl record (run record ev base pre))
      (run record ev base (pre ++ post)) := by
  rw [replay_selects c a k log noGap, ← snapshot, run_append]
  exact simulate record ev Le mono absorb post _ _ (reflexive _)

/-- A clean reopen from the previous image (cut `a0`, after `pre`) is
`Le`-behind the reopen from the in-flight image (cut `a`, after `pre ++ mid`). -/
theorem clean_behind_reopened (record : σ → E → σ) (ev : σ → σ) (Le : σ → σ → Prop)
    (reflexive : ∀ x, Le x x) (mono : ∀ x y e, Le x y → Le (record x e) (record y e))
    (absorb : ∀ x y, Le x y → Le x (ev y))
    (base : σ) (pre mid post : List (Op E)) (a0 a : Nat) (k : K) (log : List (Frame K E))
    (older : after a0 k log = frames mid ++ frames post) (newer : after a k log = frames post) :
    Le ((after a0 k log).foldl record (run record ev base pre))
      ((after a k log).foldl record (run record ev base (pre ++ mid))) := by
  rw [older, newer, List.foldl_append, run_append]
  exact fold_mono record Le mono (frames post) _ _
    (simulate record ev Le mono absorb mid _ _ (reflexive _))

end Reopen

/-! ## Retention windows -/

section Windows

variable {K E : Type} [DecidableEq K]

theorem dropDrop : ∀ (m n : Nat) (l : List E), (l.drop m).drop n = l.drop (m + n)
  | 0, _, _ => by simp
  | _ + 1, _, [] => by simp
  | m + 1, n, _ :: xs => by
    rw [Nat.add_right_comm]
    exact dropDrop m n xs

theorem dropAppend : ∀ (d : Nat) (l r : List E), d ≤ l.length → (l ++ r).drop d = l.drop d ++ r
  | 0, _, _, _ => rfl
  | _ + 1, [], _, h => absurd h (Nat.not_succ_le_zero _)
  | d + 1, _ :: xs, r, h => dropAppend d xs r (by simp only [List.length_cons] at h; omega)

/-- `record_at` on one shard. -/
def recordIn (limit : Nat) (w : Window E) (e : E) : Window E := w.record limit e

/-- An unlogged maintenance eviction: the oldest entry moves into the floor. -/
def evictOldest (w : Window E) : Window E :=
  match w.entries with
  | [] => w
  | _ :: rest => ⟨w.floor + 1, rest⟩

/-- `b` is `a` with more of its oldest entries evicted. -/
def Behind (a b : Window E) : Prop :=
  a.high = b.high ∧ a.floor ≤ b.floor ∧ b.entries = a.entries.drop (b.floor - a.floor)

theorem behind_refl (a : Window E) : Behind a a :=
  ⟨rfl, Nat.le_refl _, by simp⟩

theorem behind_evict {a b : Window E} (h : Behind a b) : Behind a (evictOldest b) := by
  rcases b with ⟨floor, entries⟩
  cases entries with
  | nil => exact h
  | cons x rest =>
    obtain ⟨high, le, kept⟩ := h
    have high' : a.high = floor + (rest.length + 1) := high
    have le' : a.floor ≤ floor := le
    have kept' : x :: rest = a.entries.drop (floor - a.floor) := kept
    have dropped : rest = a.entries.drop (floor - a.floor + 1) := by
      have once : (x :: rest).drop 1 = (a.entries.drop (floor - a.floor)).drop 1 := by
        rw [← kept']
      rw [dropDrop] at once
      exact once
    show a.high = (floor + 1) + rest.length ∧ a.floor ≤ floor + 1 ∧
      rest = a.entries.drop (floor + 1 - a.floor)
    refine ⟨by omega, by omega, ?_⟩
    rw [show floor + 1 - a.floor = floor - a.floor + 1 by omega]
    exact dropped

theorem trim_behind (L : List E) (d limit : Nat) (fits : d ≤ L.length) :
    (L.drop d).drop ((L.drop d).length - limit) =
      (L.drop (L.length - limit)).drop (d + ((L.drop d).length - limit) - (L.length - limit)) := by
  rw [dropDrop, dropDrop, List.length_drop]
  congr 1
  omega

theorem behind_record (limit : Nat) (e : E) {a b : Window E} (h : Behind a b) :
    Behind (a.record limit e) (b.record limit e) := by
  obtain ⟨high, le, kept⟩ := h
  have highs : (a.record limit e).high = (b.record limit e).high := by
    rw [Retention.published_advance_gets_one_sequence, Retention.published_advance_gets_one_sequence, high]
  have lenB : b.entries.length = a.entries.length - (b.floor - a.floor) := by
    rw [kept, List.length_drop]
  have fits : b.floor - a.floor ≤ a.entries.length := by
    have sum : a.floor + a.entries.length = b.floor + b.entries.length := high
    omega
  have fitsL : b.floor - a.floor ≤ (a.entries ++ [e]).length := by
    rw [List.length_append]
    omega
  have appended : b.entries ++ [e] = (a.entries ++ [e]).drop (b.floor - a.floor) := by
    rw [kept, dropAppend _ _ _ fits]
  refine ⟨highs, ?_, ?_⟩
  · show a.floor + ((a.entries ++ [e]).length - limit) ≤ b.floor + ((b.entries ++ [e]).length - limit)
    simp only [List.length_append, List.length_cons, List.length_nil]
    omega
  · show (b.entries ++ [e]).drop ((b.entries ++ [e]).length - limit) =
      ((a.entries ++ [e]).drop ((a.entries ++ [e]).length - limit)).drop
        ((b.floor + ((b.entries ++ [e]).length - limit)) - (a.floor + ((a.entries ++ [e]).length - limit)))
    rw [appended, trim_behind (a.entries ++ [e]) (b.floor - a.floor) limit fitsL]
    congr 1
    omega

/-- A reopened shard has the live shard's high water and sequences; the live
shard only evicted more of its oldest entries. -/
theorem window_reopen_behind_live (limit : Nat) (base : Window E) (pre post : List (Op E))
    (c a : Nat) (k : K) (log : List (Frame K E)) (snapshot : frames post = after a k log)
    (noGap : a ≤ c → ∀ f ∈ log, f.key = k → a < f.gen → c < f.gen) :
    Behind ((replayed c a k (onDisk c log)).foldl (recordIn limit)
        (run (recordIn limit) evictOldest base pre))
      (run (recordIn limit) evictOldest base (pre ++ post)) :=
  reopened_behind_live (recordIn limit) evictOldest Behind behind_refl
    (fun _ _ e h => behind_record limit e h) (fun _ _ h => behind_evict h)
    base pre post c a k log snapshot noGap

/-- A clean reopen from the previous image is behind the reopen at mixed cuts:
the in-flight image never loses a sequence or lowers a floor. -/
theorem window_clean_behind_reopen (limit : Nat) (base : Window E) (pre mid post : List (Op E))
    (a0 a : Nat) (k : K) (log : List (Frame K E))
    (older : after a0 k log = frames mid ++ frames post) (newer : after a k log = frames post) :
    Behind ((after a0 k log).foldl (recordIn limit)
        (run (recordIn limit) evictOldest base pre))
      ((after a k log).foldl (recordIn limit)
        (run (recordIn limit) evictOldest base (pre ++ mid))) :=
  clean_behind_reopened (recordIn limit) evictOldest Behind behind_refl
    (fun _ _ e h => behind_record limit e h) (fun _ _ h => behind_evict h)
    base pre mid post a0 a k log older newer

end Windows

end Logkeeper.Feed.Restart
