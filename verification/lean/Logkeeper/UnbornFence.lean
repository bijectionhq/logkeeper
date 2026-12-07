import Std

/-!
# UNBORN-FENCE: an unborn fence and a birth never both succeed

A projection of one database's head key (`head/<pool>/<hh>/<db>`) under the
register assumption `A-obj-cas` (src/register.rs): a conditional put is a
linearizable compare-and-set, and a GET returns the latest value. The only
writers of the key are, by product write site:

| Model | Rust |
| --- | --- |
| `Write.birth` | `HeadAuthority::birth` → `put_head(.., Condition::Absent)` → `write_head_record` |
| `Write.retire` | `HeadAuthority::retire_unborn`: `registers.put(.., Condition::Absent)` |
| `Write.replace` | seal (`put_head(.., Condition::Matches(tag))`) and `set_annex` (`write_head_record(.., Matches(tag))`), whose `tag` comes from `read_head` |
| `stored`, `readHead` | `read_slot`, `Log::read_head` (the `RetiredUnborn` refusal) |
| `readAmbiguous` | `read_ambiguous_head` (four reads, `Busy` retried) |
| `birthOutcome`, `birthRun` | `HeadAuthority::birth` after and before preflight (`scoped`, `initial_head`, `check_basis`) |
| `retireOutcome`, `settleRetire` | `HeadAuthority::retire_unborn`'s reply and its re-read |
| `decodeSlot`, `decodeReceipt` | `HeadSlot::decode`, `UnbornFenceReceipt::decode` |

Ghost fields `headTags`, `born` and `retired` record every tag issued to a
head write, whether a birth landed, and which receipt a retire landed.

Ruling (logkeeper-c7, 2026-12-07): the law is "no birth installs or reports
history over a RetiredUnborn slot". A birth may refuse earlier with its own
preflight refusal; a birth that passes preflight refuses with RetiredUnborn
whenever the register answers it.
-/

namespace Logkeeper.UnbornFence

/-- A head record; `nonce` identifies the birth or seal that wrote it and
`history` stands for the head value. -/
structure Record where
  version : Nat
  nonce : Nat
  history : Nat
deriving DecidableEq

/-- `UnbornFenceReceipt`. -/
structure Receipt where
  child : Nat
  feedKey : Nat
  reservation : Nat
  decision : Nat
  headVersion : Nat
deriving DecidableEq

/-- `RetireUnborn`. -/
structure Order where
  child : Nat
  feedKey : Nat
  reservation : Nat
  decision : Nat

/-- `RetireUnborn::receipt`: the fence always records head version 1. -/
def Order.receipt (o : Order) : Receipt := ⟨o.child, o.feedKey, o.reservation, o.decision, 1⟩

/-- `HeadSlot`. -/
inductive Slot
  | head (r : Record)
  | retired (x : Receipt)
deriving DecidableEq

/-- `Condition`: `If-None-Match: *` or `If-Match: <tag>`. There is no
unconditional put. -/
inductive Condition
  | absent
  | ifMatch (tag : Nat)

def holds : Condition → Option (Slot × Nat) → Bool
  | .absent, none => true
  | .ifMatch t, some (_, t') => decide (t = t')
  | _, _ => false

inductive Write
  | birth (r : Record)
  | retire (x : Receipt)
  | replace (tag : Nat) (r : Record)

def Write.condition : Write → Condition
  | .birth _ => .absent
  | .retire _ => .absent
  | .replace t _ => .ifMatch t

/-- One head key with its tag counter (every landed put has a fresh tag)
and the ghost history. -/
structure Key where
  slot : Option (Slot × Nat)
  counter : Nat
  headTags : List Nat
  born : Bool
  retired : Option Receipt

def init : Key := ⟨none, 0, [], false, none⟩

/-- A put whose condition held. -/
def land (k : Key) : Write → Key
  | .birth r => ⟨some (.head r, k.counter + 1), k.counter + 1, (k.counter + 1) :: k.headTags, true, k.retired⟩
  | .retire x => ⟨some (.retired x, k.counter + 1), k.counter + 1, k.headTags, k.born, some x⟩
  | .replace _ r => ⟨some (.head r, k.counter + 1), k.counter + 1, (k.counter + 1) :: k.headTags, k.born, k.retired⟩

/-- A conditional put that reaches the store. -/
def cas (k : Key) (w : Write) : Key := if holds w.condition k.slot then land k w else k

/-- Seal and `set_annex` replace only under a tag that `read_head` returned,
and `read_head` returns only head slots (`readHead`), so the tag is one
issued to a head write. -/
def Admissible (k : Key) : Write → Prop
  | .birth _ => True
  | .retire _ => True
  | .replace t _ => t ∈ k.headTags

inductive Step : Key → Key → Prop
  | write {k : Key} {w : Write} (ok : Admissible k w) : Step k (cas k w)

inductive Star : Key → Key → Prop
  | refl (k : Key) : Star k k
  | step {a b c : Key} : Step a b → Star b c → Star a c

structure Inv (k : Key) : Prop where
  tags_issued : ∀ t ∈ k.headTags, t ≤ k.counter
  empty : k.slot = none → k.counter = 0 ∧ k.headTags = [] ∧ k.born = false ∧ k.retired = none
  head : ∀ r t, k.slot = some (.head r, t) → t ∈ k.headTags ∧ k.born = true ∧ k.retired = none
  retired : ∀ x t, k.slot = some (.retired x, t) → t ∉ k.headTags ∧ k.born = false ∧ k.retired = some x

theorem holds_absent {s : Option (Slot × Nat)} (h : holds .absent s = true) : s = none := by
  cases s with
  | none => rfl
  | some p =>
    obtain ⟨v, t⟩ := p
    simp [holds] at h

theorem holds_match {t : Nat} {s : Option (Slot × Nat)} (h : holds (.ifMatch t) s = true) :
    ∃ v, s = some (v, t) := by
  cases s with
  | none => simp [holds] at h
  | some p =>
    obtain ⟨v, u⟩ := p
    have e : t = u := by simpa [holds] using h
    exact ⟨v, by rw [e]⟩

theorem inv_init : Inv init := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro t ht
    simp [init] at ht
  · intro _
    exact ⟨rfl, rfl, rfl, rfl⟩
  · intro r t h
    simp [init] at h
  · intro x t h
    simp [init] at h

theorem inv_land_birth {k : Key} {r : Record} (inv : Inv k) (empty : k.slot = none) :
    Inv (land k (.birth r)) := by
  obtain ⟨_, tags0, _, ret0⟩ := inv.empty empty
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro t ht
    have ht' : t ∈ (k.counter + 1) :: k.headTags := ht
    rw [tags0] at ht'
    have e : t = k.counter + 1 := by simpa using ht'
    show t ≤ k.counter + 1
    omega
  · intro h
    have h' : some (Slot.head r, k.counter + 1) = none := h
    cases h'
  · intro r' t h
    have h' : some (Slot.head r, k.counter + 1) = some (Slot.head r', t) := h
    have e : k.counter + 1 = t := congrArg Prod.snd (Option.some.inj h')
    refine ⟨?_, rfl, ret0⟩
    show t ∈ (k.counter + 1) :: k.headTags
    rw [← e]
    simp
  · intro x t h
    have h' : some (Slot.head r, k.counter + 1) = some (Slot.retired x, t) := h
    cases h'

theorem inv_land_retire {k : Key} {x : Receipt} (inv : Inv k) (empty : k.slot = none) :
    Inv (land k (.retire x)) := by
  obtain ⟨_, tags0, born0, _⟩ := inv.empty empty
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro t ht
    have ht' : t ∈ k.headTags := ht
    rw [tags0] at ht'
    simp at ht'
  · intro h
    have h' : some (Slot.retired x, k.counter + 1) = none := h
    cases h'
  · intro r t h
    have h' : some (Slot.retired x, k.counter + 1) = some (Slot.head r, t) := h
    cases h'
  · intro x' t h
    have h' : some (Slot.retired x, k.counter + 1) = some (Slot.retired x', t) := h
    have e : Slot.retired x = Slot.retired x' := congrArg Prod.fst (Option.some.inj h')
    have ex : x = x' := Slot.retired.inj e
    refine ⟨?_, born0, ?_⟩
    · show t ∉ k.headTags
      rw [tags0]
      simp
    · show some x = some x'
      rw [ex]

theorem inv_land_replace {k : Key} {u : Nat} {r : Record} (inv : Inv k)
    (ok : Admissible k (.replace u r)) (h : holds (Write.replace u r).condition k.slot = true) :
    Inv (land k (.replace u r)) := by
  have mem : u ∈ k.headTags := ok
  obtain ⟨v, hv⟩ := holds_match h
  cases v with
  | retired x => exact absurd mem (inv.retired x u hv).1
  | head r0 =>
    obtain ⟨_, born0, ret0⟩ := inv.head r0 u hv
    refine ⟨?_, ?_, ?_, ?_⟩
    · intro t ht
      have ht' : t ∈ (k.counter + 1) :: k.headTags := ht
      show t ≤ k.counter + 1
      rcases List.mem_cons.mp ht' with e | m
      · omega
      · have le := inv.tags_issued t m
        omega
    · intro h'
      have h'' : some (Slot.head r, k.counter + 1) = none := h'
      cases h''
    · intro r' t h'
      have h'' : some (Slot.head r, k.counter + 1) = some (Slot.head r', t) := h'
      have e : k.counter + 1 = t := congrArg Prod.snd (Option.some.inj h'')
      refine ⟨?_, born0, ret0⟩
      show t ∈ (k.counter + 1) :: k.headTags
      rw [← e]
      simp
    · intro x t h'
      have h'' : some (Slot.head r, k.counter + 1) = some (Slot.retired x, t) := h'
      cases h''

theorem inv_cas {k : Key} {w : Write} (inv : Inv k) (ok : Admissible k w) : Inv (cas k w) := by
  unfold cas
  split
  · rename_i h
    cases w with
    | birth r => exact inv_land_birth inv (holds_absent h)
    | retire x => exact inv_land_retire inv (holds_absent h)
    | replace u r => exact inv_land_replace inv ok h
  · exact inv

theorem star_inv {a b : Key} (path : Star a b) : Inv a → Inv b := by
  induction path with
  | refl => exact fun inv => inv
  | step s _ ih =>
    intro inv
    cases s with
    | write ok => exact ih (inv_cas inv ok)

/-- `retire_unborn` and `birth` both create with `Condition::Absent`: at most
one of them ever lands on a key. -/
theorem at_most_one {k : Key} (inv : Inv k) : ¬ (k.born = true ∧ k.retired.isSome = true) := by
  intro both
  obtain ⟨born, ret⟩ := both
  cases hs : k.slot with
  | none =>
    rw [(inv.empty hs).2.2.1] at born
    simp at born
  | some p =>
    obtain ⟨v, t⟩ := p
    cases v with
    | head r =>
      rw [(inv.head r t hs).2.2] at ret
      simp at ret
    | retired x =>
      rw [(inv.retired x t hs).2.1] at born
      simp at born

theorem reachable_at_most_one {k : Key} (path : Star init k) :
    ¬ (k.born = true ∧ k.retired.isSome = true) :=
  at_most_one (star_inv path inv_init)

/-- No product write changes a retired slot. -/
theorem retired_step {k k' : Key} {x : Receipt} {t : Nat} (inv : Inv k)
    (slot : k.slot = some (.retired x, t)) (s : Step k k') : k' = k := by
  cases s with
  | write ok =>
    rename_i w
    have refused : ¬ holds w.condition k.slot = true := by
      intro h
      cases w with
      | birth r =>
        have e := holds_absent h
        rw [slot] at e
        cases e
      | retire y =>
        have e := holds_absent h
        rw [slot] at e
        cases e
      | replace u r =>
        have mem : u ∈ k.headTags := ok
        obtain ⟨v, hv⟩ := holds_match h
        rw [slot] at hv
        have e : t = u := congrArg Prod.snd (Option.some.inj hv)
        rw [← e] at mem
        exact (inv.retired x t slot).1 mem
    unfold cas
    rw [if_neg refused]

theorem retired_forever {a b : Key} {x : Receipt} {t : Nat} (path : Star a b) :
    Inv a → a.slot = some (.retired x, t) → b = a := by
  induction path with
  | refl => exact fun _ _ => rfl
  | step s _ ih =>
    intro inv slot
    have e := retired_step inv slot s
    subst e
    exact ih inv slot

/-! ## Reads -/

inductive Read
  | absent
  | head (r : Record)
  | retired (x : Receipt)
  | busy
  | failed
deriving DecidableEq

/-- `read_slot` on an answering register. -/
def stored (k : Key) : Read :=
  match k.slot with
  | none => .absent
  | some (.head r, _) => .head r
  | some (.retired x, _) => .retired x

/-- A register GET at `k`: the slot, a throttle or a failure. -/
def ReadAt (k : Key) (rd : Read) : Prop := rd = stored k ∨ rd = .busy ∨ rd = .failed

/-- A GET taken at any state the register reaches from `k`. -/
def ReadAfter (k : Key) (rd : Read) : Prop := ∃ k', Star k k' ∧ ReadAt k' rd

theorem stored_spec (k : Key) :
    (k.slot = none ∧ stored k = .absent) ∨
      (∃ r t, k.slot = some (.head r, t) ∧ stored k = .head r) ∨
      (∃ x t, k.slot = some (.retired x, t) ∧ stored k = .retired x) := by
  cases hs : k.slot with
  | none => exact Or.inl ⟨rfl, by simp [stored, hs]⟩
  | some p =>
    obtain ⟨v, t⟩ := p
    cases v with
    | head r => exact Or.inr (Or.inl ⟨r, t, rfl, by simp [stored, hs]⟩)
    | retired x => exact Or.inr (Or.inr ⟨x, t, rfl, by simp [stored, hs]⟩)

theorem read_of_retired {k : Key} {x : Receipt} {t : Nat} {rd : Read} (inv : Inv k)
    (slot : k.slot = some (.retired x, t)) (later : ReadAfter k rd) :
    rd = .retired x ∨ rd = .busy ∨ rd = .failed := by
  unfold ReadAfter at later
  obtain ⟨k', path, seen⟩ := later
  have e : k' = k := retired_forever path inv slot
  subst e
  unfold ReadAt at seen
  rcases seen with h | h | h
  · refine Or.inl ?_
    rw [h]
    simp [stored, slot]
  · exact Or.inr (Or.inl h)
  · exact Or.inr (Or.inr h)

/-- `Log::read_head`: a retired slot is the `RetiredUnborn` refusal. -/
inductive HeadRead
  | found (r : Record)
  | absent
  | retiredUnborn (x : Receipt)
  | busy
  | registerError
deriving DecidableEq

def readHead : Read → HeadRead
  | .absent => .absent
  | .head r => .found r
  | .retired x => .retiredUnborn x
  | .busy => .busy
  | .failed => .registerError

/-- Every read, seal and `set_annex` over a retired slot starts with
`read_head`, which refuses: none of them reports history or reaches a CAS. -/
theorem read_head_over_retired {k : Key} {x : Receipt} {t : Nat} {rd : Read} (inv : Inv k)
    (slot : k.slot = some (.retired x, t)) (later : ReadAfter k rd) :
    readHead rd = .retiredUnborn x ∨ readHead rd = .busy ∨ readHead rd = .registerError := by
  rcases read_of_retired inv slot later with h | h | h <;> subst h <;> simp [readHead]

theorem reads_report_no_history {k : Key} {x : Receipt} {t : Nat} {rd : Read} (inv : Inv k)
    (slot : k.slot = some (.retired x, t)) (later : ReadAfter k rd) (r : Record) :
    readHead rd ≠ .found r ∧ readHead rd ≠ .absent := by
  rcases read_head_over_retired inv slot later with h | h | h <;> rw [h] <;>
    exact ⟨by simp, by simp⟩

/-- A tag that `read_head` returns with a record is a head tag, which makes
seal's and `set_annex`'s `Write.replace` admissible. -/
theorem found_tag_is_head_tag {k : Key} {r : Record} {t : Nat} (inv : Inv k)
    (slot : k.slot = some (.head r, t)) : readHead (stored k) = .found r ∧ t ∈ k.headTags := by
  refine ⟨by simp [readHead, stored, slot], (inv.head r t slot).1⟩

/-! ## The register's replies -/

inductive Reply
  | ok
  | lost
  | ambiguous
  | busy
  | failed
deriving DecidableEq

/-- What the register may answer for a put of `w` at `k`, and whether it
landed. `Ambiguous` may hide a landed or a dropped write. -/
inductive Answer (k : Key) (w : Write) : Bool → Reply → Prop
  | landed (h : holds w.condition k.slot = true) (r : Reply) (hr : r = .ok ∨ r = .ambiguous) :
      Answer k w true r
  | refused (h : holds w.condition k.slot = false) (r : Reply) (hr : r = .lost ∨ r = .ambiguous) :
      Answer k w false r
  | dropped (r : Reply) (hr : r = .busy ∨ r = .failed ∨ r = .ambiguous) : Answer k w false r

/-! ## Birth -/

inductive Amb
  | current (r : Record)
  | retired (x : Receipt)
  | unknown

/-- `read_ambiguous_head`: up to four reads, retrying `Busy`. -/
def readAmbiguous : Nat → List Read → Amb
  | 0, _ => .unknown
  | _ + 1, [] => .unknown
  | n + 1, rd :: rest =>
    match rd with
    | .head c => .current c
    | .retired x => .retired x
    | .busy => readAmbiguous n rest
    | .absent => .unknown
    | .failed => .unknown

inductive BirthOut
  | installed (r : Record)
  | alreadyExists
  | retiredUnborn (x : Receipt)
  | busy
  | registerError
  | unknown
  | malformed
deriving DecidableEq

/-- `birth`'s `Ok(false)` arm: `self.read_head(db).await?` then `Exists`. -/
def birthAfterLoss : Read → BirthOut
  | .absent => .alreadyExists
  | .head _ => .alreadyExists
  | .retired x => .retiredUnborn x
  | .busy => .busy
  | .failed => .registerError

/-- `HeadAuthority::birth` after preflight: `put_head(&record, Absent)`. -/
def birthOutcome (sent : Record) (reply : Reply) (reads : List Read) (lossRead : Read) : BirthOut :=
  match reply with
  | .ok => .installed sent
  | .lost => birthAfterLoss lossRead
  | .ambiguous =>
    match readAmbiguous 4 reads with
    | .current c =>
      if c.nonce = sent.nonce then .installed sent
      else if sent.version ≤ c.version then birthAfterLoss lossRead
      else .unknown
    | .retired x => .retiredUnborn x
    | .unknown => .unknown
  | .busy => .busy
  | .failed => .registerError

/-- `scoped`, `initial_head` and `check_basis` run before any register
access; a failure (`NotInScope`, `Corrupted`, `RootUnavailable`, ...)
refuses with its own refusal and writes nothing. -/
def birthRun (preflight : Bool) (sent : Record) (reply : Reply) (reads : List Read)
    (lossRead : Read) : BirthOut :=
  if preflight then birthOutcome sent reply reads lossRead else .malformed

/-- The birth outcomes that neither install nor report history over `x`. -/
def Fenced (x : Receipt) : BirthOut → Prop
  | .retiredUnborn y => y = x
  | .busy => True
  | .registerError => True
  | .unknown => True
  | .malformed => True
  | .installed _ => False
  | .alreadyExists => False

theorem ambiguous_over_retired {x : Receipt} (n : Nat) (reads : List Read)
    (each : ∀ rd ∈ reads, rd = .retired x ∨ rd = .busy ∨ rd = .failed) :
    readAmbiguous n reads = .retired x ∨ readAmbiguous n reads = .unknown := by
  induction n generalizing reads with
  | zero => exact Or.inr (by simp [readAmbiguous])
  | succ n ih =>
    cases reads with
    | nil => exact Or.inr (by simp [readAmbiguous])
    | cons rd rest =>
      rcases each rd (by simp) with h | h | h
      · subst h
        exact Or.inl (by simp [readAmbiguous])
      · subst h
        have tail := ih rest (fun r m => each r (by simp [m]))
        simpa [readAmbiguous] using tail
      · subst h
        exact Or.inr (by simp [readAmbiguous])

/-- A birth over a retired slot never lands, never reports `Ok` and ends
fenced: `RetiredUnborn` of that receipt, or a register fault. -/
theorem birth_over_retired {k : Key} {x : Receipt} {t : Nat} {sent : Record} {applied : Bool}
    {reply : Reply} {reads : List Read} {lossRead : Read}
    (inv : Inv k) (slot : k.slot = some (.retired x, t))
    (answer : Answer k (.birth sent) applied reply)
    (ambiguousReads : ∀ rd ∈ reads, ReadAfter k rd) (loss : ReadAfter k lossRead) :
    applied = false ∧ reply ≠ .ok ∧ Fenced x (birthOutcome sent reply reads lossRead) := by
  have refused : holds (Write.birth sent).condition k.slot = false := by
    show holds .absent k.slot = false
    simp [holds, slot]
  have lossFenced : Fenced x (birthAfterLoss lossRead) := by
    rcases read_of_retired inv slot loss with h | h | h <;> subst h <;> simp [Fenced, birthAfterLoss]
  have ambFenced : readAmbiguous 4 reads = .retired x ∨ readAmbiguous 4 reads = .unknown :=
    ambiguous_over_retired 4 reads (fun rd m => read_of_retired inv slot (ambiguousReads rd m))
  cases answer with
  | landed h _ _ =>
    rw [refused] at h
    cases h
  | refused _ r hr =>
    refine ⟨rfl, ?_, ?_⟩
    · rcases hr with e | e <;> subst e <;> simp
    · rcases hr with e | e <;> subst e
      · exact lossFenced
      · rcases ambFenced with h | h <;> simp [birthOutcome, h, Fenced]
  | dropped r hr =>
    refine ⟨rfl, ?_, ?_⟩
    · rcases hr with e | e | e <;> subst e <;> simp
    · rcases hr with e | e | e <;> subst e
      · simp [birthOutcome, Fenced]
      · simp [birthOutcome, Fenced]
      · rcases ambFenced with h | h <;> simp [birthOutcome, h, Fenced]

/-- With preflight: a malformed birth refuses on its own, a well-formed one
as above. -/
theorem birth_run_over_retired {k : Key} {x : Receipt} {t : Nat} {sent : Record} {applied : Bool}
    {reply : Reply} {reads : List Read} {lossRead : Read}
    (inv : Inv k) (slot : k.slot = some (.retired x, t))
    (answer : Answer k (.birth sent) applied reply)
    (ambiguousReads : ∀ rd ∈ reads, ReadAfter k rd) (loss : ReadAfter k lossRead)
    (preflight : Bool) : Fenced x (birthRun preflight sent reply reads lossRead) := by
  cases preflight with
  | false => simp [birthRun, Fenced]
  | true => exact (birth_over_retired inv slot answer ambiguousReads loss).2.2

/-- A birth that passes preflight and whose register exchange answers (the
put replies and the re-read returns the slot) refuses with `RetiredUnborn`. -/
theorem birth_answered_is_retired_unborn {k : Key} {x : Receipt} {t : Nat} {sent : Record}
    {reads : List Read} {lossRead : Read} {reply : Reply} (inv : Inv k)
    (slot : k.slot = some (.retired x, t))
    (ambiguousReads : ∀ rd ∈ reads, ReadAfter k rd) (loss : ReadAfter k lossRead)
    (answered : (reply = .lost ∧ lossRead ≠ .busy ∧ lossRead ≠ .failed) ∨
      (reply = .ambiguous ∧ readAmbiguous 4 reads ≠ .unknown)) :
    birthOutcome sent reply reads lossRead = .retiredUnborn x := by
  rcases answered with ⟨e, nb, nf⟩ | ⟨e, na⟩
  · subst e
    rcases read_of_retired inv slot loss with h | h | h
    · subst h
      rfl
    · exact absurd h nb
    · exact absurd h nf
  · subst e
    rcases ambiguous_over_retired 4 reads
        (fun rd m => read_of_retired inv slot (ambiguousReads rd m)) with h | h
    · simp [birthOutcome, h]
    · exact absurd h na

/-! ## Retirement -/

inductive RetireOut
  | retired (x : Receipt)
  | occupied (r : Record)
  | conflict
  | unknown
  | busy
  | registerError
deriving DecidableEq

/-- `retire_unborn`'s `Lost | Ambiguous` arm: settle by `read_slot`. -/
def settleRetire (receipt : Receipt) : Read → RetireOut
  | .head r => .occupied r
  | .retired p => if p = receipt then .retired p else .conflict
  | .absent => .unknown
  | .busy => .unknown
  | .failed => .unknown

def retireOutcome (receipt : Receipt) (reply : Reply) (reread : Read) : RetireOut :=
  match reply with
  | .ok => .retired receipt
  | .lost => settleRetire receipt reread
  | .ambiguous => settleRetire receipt reread
  | .busy => .busy
  | .failed => .registerError

theorem settle_reports_only_its_receipt {receipt y : Receipt} {rd : Read}
    (out : settleRetire receipt rd = .retired y) : y = receipt := by
  cases rd with
  | retired p =>
    by_cases same : p = receipt
    · have e : settleRetire receipt (.retired p) = .retired p := if_pos same
      rw [e] at out
      cases out
      exact same
    · have e : settleRetire receipt (.retired p) = .conflict := if_neg same
      rw [e] at out
      cases out
  | _ => simp [settleRetire] at out

/-- The unsigned receipt a retire reports is exactly the receipt it put:
RTDB's register can only hold the CAS value or its identical re-read. -/
theorem retire_reports_only_its_receipt {receipt y : Receipt} {reply : Reply} {rd : Read}
    (out : retireOutcome receipt reply rd = .retired y) : y = receipt := by
  cases reply with
  | ok =>
    have e : retireOutcome receipt .ok rd = .retired receipt := rfl
    rw [e] at out
    cases out
    rfl
  | lost => exact settle_reports_only_its_receipt out
  | ambiguous => exact settle_reports_only_its_receipt out
  | busy => simp [retireOutcome] at out
  | failed => simp [retireOutcome] at out

/-- An ambiguous retire resolves only to the identical receipt, an occupying
head, a conflict, or unknown. -/
theorem ambiguous_retire_resolves (receipt : Receipt) (rd : Read) :
    retireOutcome receipt .ambiguous rd = .retired receipt ∨
      (∃ r, retireOutcome receipt .ambiguous rd = .occupied r) ∨
      retireOutcome receipt .ambiguous rd = .conflict ∨
      retireOutcome receipt .ambiguous rd = .unknown := by
  cases rd with
  | head r => exact Or.inr (Or.inl ⟨r, rfl⟩)
  | retired p =>
    by_cases px : p = receipt
    · subst px
      exact Or.inl (if_pos rfl)
    · exact Or.inr (Or.inr (Or.inl (if_neg px)))
  | absent => exact Or.inr (Or.inr (Or.inr rfl))
  | busy => exact Or.inr (Or.inr (Or.inr rfl))
  | failed => exact Or.inr (Or.inr (Or.inr rfl))

/-- `Ok` means the receipt landed. -/
theorem retire_ok_installs {k : Key} {receipt : Receipt} {applied : Bool}
    (answer : Answer k (.retire receipt) applied .ok) :
    applied = true ∧ (cas k (.retire receipt)).slot = some (.retired receipt, k.counter + 1) ∧
      (cas k (.retire receipt)).retired = some receipt := by
  cases answer with
  | landed h _ _ =>
    have e : cas k (.retire receipt) = land k (.retire receipt) := if_pos h
    rw [e]
    exact ⟨rfl, rfl, rfl⟩
  | refused _ _ hr => rcases hr with h | h <;> cases h
  | dropped _ hr => rcases hr with h | h | h <;> cases h

/-- A settled receipt is the one stored at the re-read. -/
theorem settle_retired_is_stored {k : Key} {receipt y : Receipt} {rd : Read} (seen : ReadAt k rd)
    (out : settleRetire receipt rd = .retired y) :
    y = receipt ∧ ∃ t, k.slot = some (.retired receipt, t) := by
  refine ⟨settle_reports_only_its_receipt out, ?_⟩
  unfold ReadAt at seen
  rcases seen with h | h | h
  · rcases stored_spec k with ⟨_, e⟩ | ⟨r, t, _, e⟩ | ⟨x, t, hs, e⟩
    · rw [h, e] at out
      simp [settleRetire] at out
    · rw [h, e] at out
      simp [settleRetire] at out
    · rw [h, e] at out
      by_cases px : x = receipt
      · exact ⟨t, by rw [hs, px]⟩
      · have c : settleRetire receipt (.retired x) = .conflict := if_neg px
        rw [c] at out
        cases out
  · rw [h] at out
    simp [settleRetire] at out
  · rw [h] at out
    simp [settleRetire] at out

/-- `RetireUnbornConflict` means a different receipt holds the slot. -/
theorem settle_conflict_is_other {k : Key} {receipt : Receipt} {rd : Read} (seen : ReadAt k rd)
    (out : settleRetire receipt rd = .conflict) :
    ∃ p t, p ≠ receipt ∧ k.slot = some (.retired p, t) := by
  unfold ReadAt at seen
  rcases seen with h | h | h
  · rcases stored_spec k with ⟨_, e⟩ | ⟨r, t, _, e⟩ | ⟨x, t, hs, e⟩
    · rw [h, e] at out
      simp [settleRetire] at out
    · rw [h, e] at out
      simp [settleRetire] at out
    · rw [h, e] at out
      by_cases px : x = receipt
      · have c : settleRetire receipt (.retired x) = .retired x := if_pos px
        rw [c] at out
        cases out
      · exact ⟨x, t, px, hs⟩
  · rw [h] at out
    simp [settleRetire] at out
  · rw [h] at out
    simp [settleRetire] at out

/-- `Occupied` means a born head holds the slot and no fence ever landed. -/
theorem settle_occupied_is_head {k : Key} {receipt : Receipt} {rd : Read} {r : Record}
    (inv : Inv k) (seen : ReadAt k rd) (out : settleRetire receipt rd = .occupied r) :
    (∃ t, k.slot = some (.head r, t)) ∧ k.born = true ∧ k.retired = none := by
  unfold ReadAt at seen
  rcases seen with h | h | h
  · rcases stored_spec k with ⟨_, e⟩ | ⟨r0, t, hs, e⟩ | ⟨x, t, _, e⟩
    · rw [h, e] at out
      simp [settleRetire] at out
    · rw [h, e] at out
      have out' : RetireOut.occupied r0 = .occupied r := out
      have same : r0 = r := RetireOut.occupied.inj out'
      rw [same] at hs
      exact ⟨⟨t, hs⟩, (inv.head r t hs).2⟩
    · rw [h, e] at out
      by_cases px : x = receipt
      · have c : settleRetire receipt (.retired x) = .retired x := if_pos px
        rw [c] at out
        cases out
      · have c : settleRetire receipt (.retired x) = .conflict := if_neg px
        rw [c] at out
        cases out
  · rw [h] at out
    simp [settleRetire] at out
  · rw [h] at out
    simp [settleRetire] at out

/-! ## Decoding

The tags `logkeeper/head/v20\0` and `logkeeper/retired-unborn/v1\0` differ
at byte 10, so neither is a prefix of the other; the model keeps only that
fact, as one-element tags. Fields are one element each. -/

def headTag : List Nat := [0]
def retiredTag : List Nat := [1]

def encodeReceipt (x : Receipt) : List Nat :=
  retiredTag ++ [x.child, x.feedKey, x.reservation, x.decision, x.headVersion]

def encodeHead (r : Record) : List Nat := headTag ++ [r.version, r.nonce, r.history]

/-- `UnbornFenceReceipt::decode`: the tag, the fields, head version 1, no
trailing bytes. -/
def decodeReceipt (b : List Nat) : Option Receipt :=
  match b with
  | [t, c, f, r, d, v] => if t = 1 ∧ v = 1 then some ⟨c, f, r, d, v⟩ else none
  | _ => none

def decodeHead (b : List Nat) : Option Record :=
  match b with
  | [t, v, n, h] => if t = 0 then some ⟨v, n, h⟩ else none
  | _ => none

/-- `HeadSlot::decode`: retired-tagged bytes decode only as a receipt. -/
def decodeSlot (b : List Nat) : Option Slot :=
  if retiredTag.isPrefixOf b then (decodeReceipt b).map .retired else (decodeHead b).map .head

theorem decode_encode_receipt (x : Receipt) (one : x.headVersion = 1) :
    decodeSlot (encodeReceipt x) = some (.retired x) := by
  obtain ⟨c, f, r, d, v⟩ := x
  change v = 1 at one
  subst one
  first
    | rfl
    | simp [decodeSlot, decodeReceipt, encodeReceipt, retiredTag]

theorem order_receipt_decodes (o : Order) :
    decodeSlot (encodeReceipt o.receipt) = some (.retired o.receipt) :=
  decode_encode_receipt o.receipt rfl

theorem decode_encode_head (r : Record) : decodeSlot (encodeHead r) = some (.head r) := by
  obtain ⟨v, n, h⟩ := r
  first
    | rfl
    | simp [decodeSlot, decodeHead, encodeHead, headTag, retiredTag]

theorem decoded_receipt_is_version_one {b : List Nat} {x : Receipt}
    (ok : decodeReceipt b = some x) : x.headVersion = 1 := by
  unfold decodeReceipt at ok
  split at ok
  · split at ok
    · rename_i cond
      cases ok
      exact cond.2
    · cases ok
  · cases ok

/-- Retired-tagged bytes never report history. -/
theorem retired_tag_never_reports_history {b : List Nat} (tagged : retiredTag.isPrefixOf b = true)
    (r : Record) : decodeSlot b ≠ some (.head r) := by
  unfold decodeSlot
  rw [if_pos tagged]
  cases decodeReceipt b <;> simp

/-! ## Mutation controls -/

section Controls

def rec0 : Record := ⟨1, 7, 0⟩
def fence0 : Receipt := ⟨5, 5, 2, 3, 1⟩
def fence1 : Receipt := ⟨5, 5, 2, 4, 1⟩

/-- Control 1: write the retired slot unconditionally (`Condition::Any`).
It lands over a born head: born and retired both hold, against
`at_most_one`. -/
def retireAny (k : Key) (x : Receipt) : Key := land k (.retire x)

def bornKey : Key := cas init (.birth rec0)

theorem control_retire_any :
    bornKey.slot = some (.head rec0, 1) ∧ (retireAny bornKey fence0).slot = some (.retired fence0, 2) ∧
      (retireAny bornKey fence0).born = true ∧ (retireAny bornKey fence0).retired.isSome = true := by
  decide

/-- Control 2: a birth that finds a retired slot overwrites it. The slot
leaves `RetiredUnborn` (against `retired_forever`), born and retired both
hold, and `read_head` then reports history. -/
def birthOverwrites (k : Key) (r : Record) : Key :=
  match k.slot with
  | some (.retired _, _) => land k (.birth r)
  | _ => cas k (.birth r)

def fencedKey : Key := cas init (.retire fence0)

theorem control_birth_overwrites :
    fencedKey.slot = some (.retired fence0, 1) ∧
      (birthOverwrites fencedKey rec0).slot = some (.head rec0, 2) ∧
      (birthOverwrites fencedKey rec0).born = true ∧
      (birthOverwrites fencedKey rec0).retired = some fence0 ∧
      readHead (stored (birthOverwrites fencedKey rec0)) = .found rec0 := by
  decide

/-- Control 3: settle a lost or ambiguous retire as `RetiredUnborn` whatever
receipt the re-read finds. It reports another order's receipt, against
`retire_reports_only_its_receipt`. -/
def settleRetireLax (receipt : Receipt) : Read → RetireOut
  | .retired p => .retired p
  | rd => settleRetire receipt rd

theorem control_settle_other_receipt :
    settleRetireLax fence0 (.retired fence1) = .retired fence1 ∧ fence1 ≠ fence0 ∧
      settleRetire fence0 (.retired fence1) = .conflict := by
  decide

end Controls

end Logkeeper.UnbornFence
