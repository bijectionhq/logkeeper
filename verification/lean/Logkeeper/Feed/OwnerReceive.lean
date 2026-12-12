namespace Logkeeper.Feed.OwnerReceive

/-! POOLFEED-OWNER-RECEIVE: authenticated and durable owner mutations.

A projection of `OwnerJournals::{receive,with_journal}` and of the module
function `apply` in `keeper/src/store/owner/incoming.rs`, of
`OwnerJournal::{begin_backfill,ingest,watermark,replicate_checkpoint,
record_checkpoint_floor,writable,persist_with}` in `keeper/src/store/owner.rs`,
of `OwnerStream::{begin_backfill,ingest,watermark,replicate_checkpoint}` in
`keeper/src/advances/owner.rs` with `Checkpoints::{replicate,record_floor}`,
and of `WireReader::open` under `decode_request` and `decode_reply` in
`proto/src/wire/decode.rs`.

The authorization step reduces the caller certificate to its node, cell and
whether its pool is the keepers pool, and a mutation to its kind and the
keeper it names (the source keeper of `Backfill`, `Watermark`, `Forward` and
`Boundary`, the checkpoint owner of `Replicate`). Keepers, cells and
positions are numbers.

The journal step follows one mutation for one source and one replicated
checkpoint issuer: the owner high water, that source's registration
(backfill floor and through, high water, retained positions, watermark and
view), that issuer's chain of `(seq, previous)` links, and its retired floor.
`plan` is the pure `OwnerStream` decision: keep the state and reply, or write
a new state and reply. `receive` runs `writable` and then, for a write, one
framed append and data sync (`persist_with`) before any reply; a failed sync
is an I/O error with no reply. A replicated link and its retired floor are
two records synced in order before the acknowledgement; `receive` writes
their final state at once. The floor record is also projected on its own as
`recordFloor`: since c5763bef `OwnerJournal::record_checkpoint_floor` runs
its own `writable` check, so its refusal on a failed handle
(`record_floor_failed_refuses`) holds for every journal state and does not
rely on the caller having run `replicate_checkpoint` first.

Scope edges. View membership and owner checks (`Views::get`, LKVIEW-DISPATCH),
the marker gate and boundary markers (LKVIEW-RANGE, `opens_after_markers`),
evidence verification and range checks (POOLFEED-OWNER-SEND), watermark view
release (LKVIEW-GRACE) and a local issuer's own checkpoints (which
`replicate_checkpoint` only compares) are not projected. A delta is admitted
only on the tail of its issuer's chain; `Checkpoints::replicate` also admits
an older gap fill whose successor is a full base, which only adds
acknowledgements of links whose base is present. -/

/-! ## Authorization -/

inductive Kind where
  | backfill
  | watermark
  | forward
  | replicate
  | boundary
  | origin
  | load
  | starts
  | relay
  deriving DecidableEq, Repr

/-- The keeper the mutation names as its issuer; `Origin`, `Load`, `Starts`
and `Relay` name the caller. -/
def issuer (k : Kind) (named peer : Nat) : Nat :=
  match k with
  | .backfill => named
  | .watermark => named
  | .forward => named
  | .replicate => named
  | .boundary => named
  | .origin => peer
  | .load => peer
  | .starts => peer
  | .relay => peer

structure Caller where
  node : Nat
  cell : Nat
  keepers : Bool
  deriving DecidableEq, Repr

/-- The first check of `OwnerJournals::receive`. -/
def inScope (localCell : Option Nat) (streamCell : Nat) (c : Caller) (k : Kind) (named : Nat) : Bool :=
  decide (localCell = some streamCell) && decide (c.cell = streamCell) && c.keepers &&
    decide (issuer k named c.node = c.node)

theorem in_scope_is_same_cell_keeper {localCell : Option Nat} {streamCell : Nat} {c : Caller} {k : Kind} {named : Nat}
    (h : inScope localCell streamCell c k named = true) :
    localCell = some streamCell ∧ c.cell = streamCell ∧ c.keepers = true ∧ issuer k named c.node = c.node := by
  simp only [inScope, Bool.and_eq_true, decide_eq_true_eq] at h
  exact ⟨h.1.1.1, h.1.1.2, h.1.2, h.2⟩

/-- A keeper certificate of the stream's cell authorizes a mutation for its
own source or checkpoint issuer only. -/
theorem names_only_the_caller {localCell : Option Nat} {streamCell : Nat} {c : Caller} {k : Kind} {named : Nat}
    (h : inScope localCell streamCell c k named = true)
    (namedKind : k ≠ .origin ∧ k ≠ .load ∧ k ≠ .starts ∧ k ≠ .relay) : named = c.node := by
  have hi := (in_scope_is_same_cell_keeper h).2.2.2
  cases k with
  | backfill => exact hi
  | watermark => exact hi
  | forward => exact hi
  | replicate => exact hi
  | boundary => exact hi
  | origin => exact absurd rfl namedKind.1
  | load => exact absurd rfl namedKind.2.1
  | starts => exact absurd rfl namedKind.2.2.1
  | relay => exact absurd rfl namedKind.2.2.2

/-! ## One mutation of one stream -/

structure Src where
  floor : Nat
  through : Nat
  high : Nat
  positions : List (Nat × Nat)
  watermark : Option Int
  view : Nat
  deriving DecidableEq, Repr

structure St where
  high : Nat
  src : Option Src
  links : List (Nat × Option Nat)
  retired : Option Nat
  deriving DecidableEq, Repr

inductive Reply where
  | ack (seq : Nat)
  | busy
  deriving DecidableEq, Repr

inductive Mut where
  | backfill (floor through : Nat)
  | forward (srcSeq : Nat)
  | watermark (through : Nat) (atUs : Int) (view : Nat)
  | replicate (seq : Nat) (previous : Option Nat) (retiredBefore : Option Nat)
  deriving DecidableEq, Repr

inductive Plan where
  | keep (r : Reply)
  | write (st : St) (r : Reply)
  deriving DecidableEq, Repr

def replyOf : Plan → Reply
  | .keep r => r
  | .write _ r => r

def fresh (f t : Nat) : Src := ⟨f, t, f, [], none, 0⟩

def lookupPos (ps : List (Nat × Nat)) (q : Nat) : Option Nat := (ps.find? (fun e => e.1 == q)).map Prod.snd

def lastOf : List (Nat × Option Nat) → Option (Nat × Option Nat)
  | [] => none
  | [x] => some x
  | _ :: y :: rest => lastOf (y :: rest)

def has (links : List (Nat × Option Nat)) (x : Nat × Option Nat) : Bool := links.any (fun l => decide (l = x))

/-- `Checkpoints::replicate` for a new link: a delta extends the last link. -/
def admits (links : List (Nat × Option Nat)) (q : Nat) : Option Nat → Bool
  | none => true
  | some b =>
    match lastOf links with
    | some (last, _) => decide (last = b) && decide (b < q)
    | none => false

def below (retired : Option Nat) (q : Nat) : Bool :=
  match retired with
  | some r => decide (q < r)
  | none => false

/-- `Checkpoints::record_floor`: the issuer's first full base, above any prior floor. -/
def floorState (st : St) : Option Nat → Option St
  | some f =>
    if (st.links.find? (fun l => l.2.isNone)).map Prod.fst = some f ∧ ¬ below st.retired f ∧ st.retired ≠ some f then
      some { st with retired := some f }
    else none
  | none => none

/-- The `OwnerStream` decision for one mutation. -/
def plan (st : St) : Mut → Plan
  | .backfill f t =>
    match st.src with
    | some s =>
      if f ≤ s.high then .keep (.ack s.high)
      else .write { st with high := st.high + 1, src := some (fresh f t) } (.ack f)
    | none => .write { st with high := if f = 0 then st.high else st.high + 1, src := some (fresh f t) } (.ack f)
  | .forward q =>
    match st.src with
    | none => .keep .busy
    | some s =>
      match lookupPos s.positions q with
      | some p => .keep (.ack p)
      | none =>
        if q = s.high + 1 then
          .write { st with high := st.high + 1,
                           src := some { s with high := q, positions := s.positions ++ [(q, st.high + 1)] } }
            (.ack (st.high + 1))
        else .keep .busy
  | .watermark th a v =>
    match st.src with
    | none => .keep .busy
    | some s =>
      if s.high < s.through ∨ th ≠ s.high ∨ v = 0 ∨ v < s.view then .keep .busy
      else
        match s.watermark with
        | some b =>
          if v = s.view ∧ a ≤ b then .keep (.ack th)
          else if a < b then .keep .busy
          else .write { st with src := some { s with watermark := some a, view := v } } (.ack th)
        | none => .write { st with src := some { s with watermark := some a, view := v } } (.ack th)
  | .replicate q prev fl =>
    if has st.links (q, prev) then
      match floorState st fl with
      | some st' => .write st' (.ack q)
      | none => .keep (.ack q)
    else if below st.retired q then .keep (.ack q)
    else if st.links.any (fun l => l.1 == q) || !(admits st.links q prev) then .keep .busy
    else
      match floorState { st with links := st.links ++ [(q, prev)] } fl with
      | some st' => .write st' (.ack q)
      | none => .write { st with links := st.links ++ [(q, prev)] } (.ack q)

structure J where
  st : St
  durable : St
  failed : Bool
  deriving DecidableEq, Repr

/-- `writable`, then for a write one append and data sync before the reply. -/
def receive (j : J) (m : Mut) (syncs : Bool) : Option (J × Reply) :=
  if j.failed then none
  else
    match plan j.st m with
    | .keep r => some (j, r)
    | .write st r => if syncs then some (⟨st, st, false⟩, r) else none

/-- Every reply, acknowledgements included, is sent only once the state it
reports is the durable state. -/
theorem replies_are_durable {j j' : J} {m : Mut} {syncs : Bool} {r : Reply} (inv : j.durable = j.st)
    (h : receive j m syncs = some (j', r)) : j'.durable = j'.st ∧ j'.failed = false := by
  unfold receive at h
  by_cases hf : j.failed = true
  · rw [if_pos hf] at h
    cases h
  · rw [if_neg hf] at h
    cases hp : plan j.st m with
    | keep r0 =>
      rw [hp] at h
      change some (j, r0) = some (j', r) at h
      simp only [Option.some.injEq, Prod.mk.injEq] at h
      rw [← h.1]
      exact ⟨inv, by simpa using hf⟩
    | write st r0 =>
      rw [hp] at h
      change (if syncs = true then some ((⟨st, st, false⟩ : J), r0) else none) = some (j', r) at h
      by_cases hs : syncs = true
      · rw [if_pos hs] at h
        simp only [Option.some.injEq, Prod.mk.injEq] at h
        rw [← h.1]
        exact ⟨rfl, rfl⟩
      · rw [if_neg hs] at h
        cases h

/-- A failed handle acknowledges nothing until it is reopened. -/
theorem failed_handle_refuses (j : J) (m : Mut) (syncs : Bool) (hf : j.failed = true) : receive j m syncs = none := by
  simp [receive, hf]

/-- `OwnerJournal::record_checkpoint_floor`: its own `writable` check, then
`Checkpoints::record_floor`, and for a change one `CheckpointFloor` append and
data sync before returning. `none` is the I/O error: the caller keeps the
journal it had, so nothing is recorded. -/
def recordFloor (j : J) (f : Nat) (syncs : Bool) : Option J :=
  if j.failed then none
  else
    match floorState j.st (some f) with
    | some st' => if syncs then some ⟨st', st', false⟩ else none
    | none => some j

/-- A failed handle refuses a checkpoint floor and records nothing, whatever
ran before it on the journal: no call-order premise. -/
theorem record_floor_failed_refuses (j : J) (f : Nat) (syncs : Bool) (hf : j.failed = true) :
    recordFloor j f syncs = none := by
  simp [recordFloor, hf]

/-- A recorded floor is durable before `record_checkpoint_floor` returns, and
an unchanged floor leaves the journal as it was. -/
theorem record_floor_durable {j j' : J} {f : Nat} {syncs : Bool} (inv : j.durable = j.st)
    (h : recordFloor j f syncs = some j') : j'.durable = j'.st ∧ j'.failed = false := by
  unfold recordFloor at h
  by_cases hf : j.failed = true
  · rw [if_pos hf] at h
    cases h
  · rw [if_neg hf] at h
    cases hs : floorState j.st (some f) with
    | none =>
      rw [hs] at h
      change some j = some j' at h
      cases h
      exact ⟨inv, by simpa using hf⟩
    | some st' =>
      rw [hs] at h
      change (if syncs = true then some (⟨st', st', false⟩ : J) else none) = some j' at h
      by_cases hy : syncs = true
      · rw [if_pos hy] at h
        cases h
        exact ⟨rfl, rfl⟩
      · rw [if_neg hy] at h
        cases h

/-- What `recordFloor` writes is exactly `Checkpoints::record_floor`'s state. -/
theorem record_floor_writes {j j' : J} {f : Nat} {syncs : Bool} (h : recordFloor j f syncs = some j') :
    floorState j.st (some f) = some j'.st ∨ (floorState j.st (some f) = none ∧ j' = j) := by
  unfold recordFloor at h
  by_cases hf : j.failed = true
  · rw [if_pos hf] at h
    cases h
  · rw [if_neg hf] at h
    cases hs : floorState j.st (some f) with
    | none =>
      rw [hs] at h
      change some j = some j' at h
      cases h
      exact Or.inr ⟨rfl, rfl⟩
    | some st' =>
      rw [hs] at h
      change (if syncs = true then some (⟨st', st', false⟩ : J) else none) = some j' at h
      by_cases hy : syncs = true
      · rw [if_pos hy] at h
        cases h
        exact Or.inl rfl
      · rw [if_neg hy] at h
        cases h

/-! ## Registration, forwarding and watermarks -/

/-- A retransmitted registration below the acknowledged prefix returns the
existing source high water and changes nothing. -/
theorem retransmit_keeps_high {st : St} {s : Src} {f t : Nat} (hs : st.src = some s) (le : f ≤ s.high) :
    plan st (.backfill f t) = .keep (.ack s.high) := by
  simp [plan, hs, le]

/-- A forward is acknowledged either at the position it already holds or as
the next source sequence, at the next owner position; never past a gap. -/
theorem forward_needs_predecessor {st : St} {q p : Nat} (h : replyOf (plan st (.forward q)) = .ack p) :
    ∃ s, st.src = some s ∧ (lookupPos s.positions q = some p ∨ (q = s.high + 1 ∧ p = st.high + 1)) := by
  cases hs : st.src with
  | none => simp [plan, hs, replyOf] at h
  | some s =>
    refine ⟨s, rfl, ?_⟩
    cases hl : lookupPos s.positions q with
    | some p0 =>
      simp [plan, hs, hl, replyOf] at h
      exact Or.inl (by rw [h])
    | none =>
      by_cases c : q = s.high + 1
      · have lookup : lookupPos s.positions (s.high + 1) = none := c ▸ hl
        simp [plan, hs, hl, c, replyOf, lookup] at h
        exact Or.inr ⟨c, h.symm⟩
      · simp [plan, hs, hl, c, replyOf] at h

/-- The written forward records the acknowledged position as the owner high
water and the new source high water as exactly one past the old one. -/
theorem forward_write_records {st st' : St} {q p : Nat} (h : plan st (.forward q) = .write st' (.ack p)) :
    ∃ s, st.src = some s ∧ q = s.high + 1 ∧ p = st.high + 1 ∧ st'.high = p ∧
      st'.src = some { s with high := q, positions := s.positions ++ [(q, p)] } := by
  cases hs : st.src with
  | none => simp [plan, hs] at h
  | some s =>
    cases hl : lookupPos s.positions q with
    | some p0 => simp [plan, hs, hl] at h
    | none =>
      by_cases c : q = s.high + 1
      · subst c
        simp [plan, hs, hl] at h
        obtain ⟨hst, hp⟩ := h
        subst hst
        subst hp
        exact ⟨s, rfl, rfl, rfl, rfl, rfl⟩
      · simp [plan, hs, hl, c] at h

/-- A watermark is acknowledged only for a source whose backfill completed and
only through its whole numbered prefix. -/
theorem watermark_needs_backfill {st : St} {th v n : Nat} {a : Int}
    (h : replyOf (plan st (.watermark th a v)) = .ack n) :
    ∃ s, st.src = some s ∧ s.through ≤ s.high ∧ th = s.high ∧ n = th := by
  cases hs : st.src with
  | none => simp [plan, hs, replyOf] at h
  | some s =>
    by_cases c : s.high < s.through ∨ th ≠ s.high ∨ v = 0 ∨ v < s.view
    · simp only [plan, hs, if_pos c, replyOf] at h <;> cases h
    · have ready : s.through ≤ s.high := Nat.not_lt.mp (fun lt => c (Or.inl lt))
      have hth : th = s.high := Classical.byContradiction (fun ne => c (Or.inr (Or.inl ne)))
      refine ⟨s, rfl, ready, hth, ?_⟩
      simp only [plan, hs, if_neg c] at h
      cases hw : s.watermark with
      | none =>
        simp only [hw, replyOf, Reply.ack.injEq] at h
        exact h.symm
      | some b =>
        simp only [hw] at h
        by_cases c1 : v = s.view ∧ a ≤ b
        · rw [if_pos c1] at h
          simp only [replyOf, Reply.ack.injEq] at h
          exact h.symm
        · rw [if_neg c1] at h
          by_cases c2 : a < b
          · rw [if_pos c2] at h
            simp [replyOf] at h
          · rw [if_neg c2] at h
            simp only [replyOf, Reply.ack.injEq] at h
            exact h.symm

/-! ## Checkpoint deltas wait for their base -/

/-- Every stored delta's base is stored. -/
def Chained (links : List (Nat × Option Nat)) : Prop :=
  ∀ q b, (q, some b) ∈ links → ∃ p, (b, p) ∈ links

theorem mem_of_lastOf : ∀ {l : List (Nat × Option Nat)} {x : Nat × Option Nat}, lastOf l = some x → x ∈ l
  | [], _, h => by simp [lastOf] at h
  | [y], x, h => by
    simp only [lastOf, Option.some.injEq] at h
    rw [h]
    exact List.mem_singleton_self x
  | y :: z :: rest, x, h => by
    have h' : lastOf (z :: rest) = some x := by
      simp only [lastOf] at h
      exact h
    exact List.mem_cons_of_mem y (mem_of_lastOf h')

theorem has_mem {links : List (Nat × Option Nat)} {x : Nat × Option Nat} (h : has links x = true) : x ∈ links := by
  unfold has at h
  obtain ⟨y, hy, e⟩ := List.any_eq_true.mp h
  have same : y = x := of_decide_eq_true e
  rw [← same]
  exact hy

theorem admits_base {links : List (Nat × Option Nat)} {q b : Nat} (h : admits links q (some b) = true) :
    ∃ p, (b, p) ∈ links := by
  cases hl : lastOf links with
  | none => simp [admits, hl] at h
  | some x =>
    obtain ⟨last, p⟩ := x
    simp only [admits, hl, Bool.and_eq_true, decide_eq_true_eq] at h
    refine ⟨p, ?_⟩
    rw [← h.1]
    exact mem_of_lastOf hl

theorem floorState_links {st st' : St} {fl : Option Nat} (h : floorState st fl = some st') : st'.links = st.links := by
  cases fl with
  | none => simp [floorState] at h
  | some f =>
    simp only [floorState] at h
    split at h
    · simp only [Option.some.injEq] at h
      rw [← h] <;> rfl
    · cases h

/-- A checkpoint delta is acknowledged only when its base is stored, or when
it lies below the issuer's retired floor (its run already expired here). -/
theorem delta_needs_base {st : St} {q b n : Nat} {fl : Option Nat} (chained : Chained st.links)
    (h : replyOf (plan st (.replicate q (some b) fl)) = .ack n) :
    (∃ p, (b, p) ∈ st.links) ∨ (∃ r, st.retired = some r ∧ q < r) := by
  by_cases known : has st.links (q, some b) = true
  · exact Or.inl (chained q b (has_mem known))
  · by_cases ret : below st.retired q = true
    · right
      cases hr : st.retired with
      | none => simp [below, hr] at ret
      | some r =>
        simp only [below, hr, decide_eq_true_eq] at ret
        exact ⟨r, rfl, ret⟩
    · by_cases bad : (st.links.any (fun l => l.1 == q) || !(admits st.links q (some b))) = true
      · simp only [plan, if_neg known, if_neg ret, if_pos bad, replyOf] at h <;> cases h
      · left
        have ok : admits st.links q (some b) = true := by
          cases ha : admits st.links q (some b) with
          | true => rfl
          | false =>
            rw [ha] at bad
            simp at bad
        exact admits_base ok

theorem chained_append {links : List (Nat × Option Nat)} {q : Nat} {prev : Option Nat} (chained : Chained links)
    (ok : admits links q prev = true) : Chained (links ++ [(q, prev)]) := by
  intro x b hx
  rcases List.mem_append.mp hx with old | new
  · obtain ⟨p, hp⟩ := chained x b old
    exact ⟨p, List.mem_append_left _ hp⟩
  · have e := List.mem_singleton.mp new
    simp only [Prod.mk.injEq] at e
    obtain ⟨_, hprev⟩ := e
    rw [← hprev] at ok
    obtain ⟨p, hp⟩ := admits_base ok
    exact ⟨p, List.mem_append_left _ hp⟩

/-- A replication write keeps every stored delta's base stored. -/
theorem replicate_keeps_chain {st st' : St} {q : Nat} {prev fl : Option Nat} {r : Reply} (chained : Chained st.links)
    (h : plan st (.replicate q prev fl) = .write st' r) : Chained st'.links := by
  by_cases known : has st.links (q, prev) = true
  · simp only [plan, if_pos known] at h
    cases hf : floorState st fl with
    | none => simp [hf] at h
    | some s1 =>
      simp only [hf, Plan.write.injEq] at h
      rw [← h.1, floorState_links hf]
      exact chained
  · by_cases ret : below st.retired q = true
    · simp only [plan, if_neg known, if_pos ret] at h <;> cases h
    · by_cases bad : (st.links.any (fun l => l.1 == q) || !(admits st.links q prev)) = true
      · simp only [plan, if_neg known, if_neg ret, if_pos bad] at h <;> cases h
      · have ok : admits st.links q prev = true := by
          cases ha : admits st.links q prev with
          | true => rfl
          | false =>
            rw [ha] at bad
            simp at bad
        have grown := chained_append chained ok
        simp only [plan, if_neg known, if_neg ret, if_neg bad] at h
        cases hf : floorState { st with links := st.links ++ [(q, prev)] } fl with
        | none =>
          simp only [hf, Plan.write.injEq] at h
          rw [← h.1]
          exact grown
        | some s1 =>
          simp only [hf, Plan.write.injEq] at h
          rw [← h.1, floorState_links hf]
          exact grown

/-! ## Lazy reopening and locks -/

structure Handle where
  opens : Nat
  failed : Bool
  deriving DecidableEq, Repr

/-- `with_journal`: drop a failed journal, open the named stream on first
use, and touch no other stream's slot. -/
def withJournal (slots : Nat → Option Handle) (s : Nat) : Nat → Option Handle := fun x =>
  if x = s then
    match slots s with
    | some h => if h.failed then some ⟨h.opens + 1, false⟩ else some h
    | none => some ⟨1, false⟩
  else slots x

theorem with_journal_opens_only_the_named_stream (slots : Nat → Option Handle) (s x : Nat) (other : x ≠ s) :
    withJournal slots s x = slots x := by
  simp [withJournal, other]

theorem with_journal_keeps_a_live_journal (slots : Nat → Option Handle) (s : Nat) (h : Handle)
    (open_ : slots s = some h) (live : h.failed = false) : withJournal slots s s = some h := by
  simp [withJournal, open_, live]

theorem with_journal_reopens (slots : Nat → Option Handle) (s : Nat) :
    ∃ h, withJournal slots s s = some h ∧ h.failed = false := by
  cases hs : slots s with
  | none => exact ⟨⟨1, false⟩, by simp [withJournal, hs], rfl⟩
  | some h =>
    cases hf : h.failed with
    | true => exact ⟨⟨h.opens + 1, false⟩, by simp [withJournal, hs, hf], rfl⟩
    | false => exact ⟨h, by simp [withJournal, hs, hf], hf⟩

inductive Lock where
  | views
  | journals
  | slot (stream : Nat)
  | ownerFile (stream : Nat)
  | traffic
  | dispatch
  | deadlines
  | segmentWal
  deriving DecidableEq, Repr

/-- The locks `receive` takes for a stream: the view table, the journal
table (only to find the slot), the stream's slot, the stream's
`owner.lock` and owner WAL descriptor (open and `sync_data`), and the
traffic, dispatch and deadline tables. -/
def receiveLocks (s : Nat) : List Lock :=
  [.views, .journals, .slot s, .ownerFile s, .traffic, .dispatch, .deadlines]

theorem receive_avoids_segment_wal (s : Nat) : Lock.segmentWal ∉ receiveLocks s := by
  simp [receiveLocks]

theorem receive_avoids_other_streams (s t : Nat) (other : t ≠ s) :
    Lock.slot t ∉ receiveLocks s ∧ Lock.ownerFile t ∉ receiveLocks s := by
  simp [receiveLocks, other]

/-! ## Retired wire versions -/

/-- `wire::VERSION`. -/
def VERSION : Nat := 0xDF

/-- The retired segment wire versions the round-trip test refuses. -/
def retiredVersions : List Nat :=
  [0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xEB, 0xEC, 0xED, 0xEE, 0xEF, 0xFE]

/-- `WireReader::open`: the leading byte must be the current version. -/
def openReader (bytes : List Nat) : Option (List Nat) :=
  match bytes with
  | b :: rest => if b = VERSION then some rest else none
  | [] => none

/-- `decode_request` and `decode_reply`: open, then parse the body. -/
def decodeWith {α : Type} (parse : List Nat → Option α) (bytes : List Nat) : Option α := (openReader bytes).bind parse

theorem other_version_refused {α : Type} (parse : List Nat → Option α) (b : Nat) (rest : List Nat) (ne : b ≠ VERSION) :
    decodeWith parse (b :: rest) = none := by
  simp [decodeWith, openReader, ne]

theorem retired_version_refused {α : Type} (parse : List Nat → Option α) (b : Nat) (rest : List Nat)
    (retired : b ∈ retiredVersions) : decodeWith parse (b :: rest) = none := by
  have current : VERSION ∉ retiredVersions := by decide
  apply other_version_refused
  intro e
  rw [e] at retired
  exact current retired

/-! ## Mutation controls -/

section Controls

/-- Accept a pool node (not a keepers certificate) as the source. -/
def inScopeAnyPool (localCell : Option Nat) (streamCell : Nat) (c : Caller) (k : Kind) (named : Nat) : Bool :=
  decide (localCell = some streamCell) && decide (c.cell = streamCell) && decide (issuer k named c.node = c.node)

/-- Accept a different keeper as the source. -/
def inScopeAnyIssuer (localCell : Option Nat) (streamCell : Nat) (c : Caller) (_k : Kind) (_named : Nat) : Bool :=
  decide (localCell = some streamCell) && decide (c.cell = streamCell) && c.keepers

/-- Accept a different cell. -/
def inScopeAnyCell (localCell : Option Nat) (streamCell : Nat) (c : Caller) (k : Kind) (named : Nat) : Bool :=
  decide (localCell = some streamCell) && c.keepers && decide (issuer k named c.node = c.node)

theorem control_pool_node :
    inScope (some 1) 1 ⟨5, 1, false⟩ .forward 5 = false ∧ inScopeAnyPool (some 1) 1 ⟨5, 1, false⟩ .forward 5 = true := by
  decide

theorem control_other_keeper :
    inScope (some 1) 1 ⟨5, 1, true⟩ .forward 6 = false ∧ inScopeAnyIssuer (some 1) 1 ⟨5, 1, true⟩ .forward 6 = true := by
  decide

theorem control_other_cell :
    inScope (some 1) 1 ⟨5, 2, true⟩ .forward 5 = false ∧ inScopeAnyCell (some 1) 1 ⟨5, 2, true⟩ .forward 5 = true := by
  decide

def registered : Src := ⟨0, 3, 3, [(1, 1), (2, 2), (3, 3)], some 9, 1⟩
def st0 : St := ⟨3, some registered, [(5, none)], none⟩

/-- Register a fresh source although an acknowledged prefix exists. -/
def planFresh (st : St) (f t : Nat) : Plan :=
  .write { st with src := some (fresh f t) } (.ack f)

theorem control_fresh_registration :
    plan st0 (.backfill 0 3) = .keep (.ack 3) ∧ replyOf (planFresh st0 0 3) = .ack 0 := by
  decide

/-- Advance past a gap: accept any later source sequence. -/
def planGap (st : St) (q : Nat) : Plan :=
  match st.src with
  | some s =>
    if s.high < q then
      .write { st with high := st.high + 1, src := some { s with high := q, positions := s.positions ++ [(q, st.high + 1)] } }
        (.ack (st.high + 1))
    else .keep .busy
  | none => .keep .busy

theorem control_gap :
    plan st0 (.forward 5) = .keep .busy ∧ replyOf (planGap st0 5) = .ack 4 := by
  decide

def backfilling : St := ⟨3, some ⟨0, 7, 3, [], none, 0⟩, [], none⟩

/-- Acknowledge a watermark before backfill completes. -/
def planEarlyWatermark (st : St) (th : Nat) (a : Int) (v : Nat) : Plan :=
  match st.src with
  | some s => if th = s.high then .write { st with src := some { s with watermark := some a, view := v } } (.ack th) else .keep .busy
  | none => .keep .busy

theorem control_early_watermark :
    plan backfilling (.watermark 3 10 1) = .keep .busy ∧ replyOf (planEarlyWatermark backfilling 3 10 1) = .ack 3 := by
  decide

/-- Accept a delta without its base. -/
def planBaseless (st : St) (q : Nat) (prev : Option Nat) : Plan :=
  .write { st with links := st.links ++ [(q, prev)] } (.ack q)

theorem control_baseless_delta :
    plan st0 (.replicate 9 (some 7) none) = .keep .busy ∧ replyOf (planBaseless st0 9 (some 7)) = .ack 9 ∧
      ¬ (∃ p, ((7 : Nat), p) ∈ st0.links) := by
  refine ⟨by decide, by decide, ?_⟩
  rintro ⟨p, hp⟩
  simp [st0] at hp

/-- Acknowledge before the sync: a failed sync still replies. -/
def receiveUnsynced (j : J) (m : Mut) : Option (J × Reply) :=
  match plan j.st m with
  | .keep r => some (j, r)
  | .write st r => some (⟨st, j.durable, false⟩, r)

theorem control_ack_before_sync :
    receive ⟨st0, st0, false⟩ (.forward 4) false = none ∧
      receiveUnsynced ⟨st0, st0, false⟩ (.forward 4) ≠ none ∧
      (receiveUnsynced ⟨st0, st0, false⟩ (.forward 4)).map (fun x => decide (x.1.durable = x.1.st)) = some false := by
  decide

/-- Accept the retired wire version. -/
def openAny (bytes : List Nat) : Option (List Nat) :=
  match bytes with
  | _ :: rest => some rest
  | [] => none

theorem control_retired_version :
    openReader [0xE0, 1] = none ∧ openAny [0xE0, 1] = some [1] := by
  decide

end Controls

end Logkeeper.Feed.OwnerReceive
