namespace Logkeeper.Feed.CheckpointSend

/-! POOLFEED-OWNER-CHECKPOINT-SEND: replicate a durable checkpoint chain per peer.

A projection of `AdvanceForwarder::replicate_checkpoint` in
`server/src/advance_forwarder.rs` and its per-peer `checkpoint_lane` in
`server/src/forwarding.rs`, of `OwnerJournals::checkpoint` in
`keeper/src/store/owner/incoming.rs`, of
`OwnerJournal::{next_checkpoint,checkpoint,persist}` in
`keeper/src/store/owner.rs`, and of `Checkpoints::next_local` in
`keeper/src/advances/owner/checkpoints.rs`.

A checkpoint history is keyed by `(owner, generation)` and holds its links
in ascending sequence order (`links` is a `BTreeMap`); the local history is
`self.local`'s. The first local link is the generation's full base at
sequence 0. A journal records which local links its WAL has synced. The
checkpoint body (source vector and delta) is POOLFEED-OWNER-RETAIN; here a
link is its sequence and predecessor. The lane holds one `after` position
per peer: one `checkpoint_lane` task runs per ranked peer. -/

structure Pos where
  owner : Nat
  generation : Nat
  seq : Nat
  deriving DecidableEq, Repr

structure Link where
  seq : Nat
  previous : Option Nat
  deriving DecidableEq, Repr

structure Checkpoints where
  /-- `self.local`: this owner and its generation. -/
  me : Nat × Nat
  histories : Nat × Nat → List Link

/-- The exclusive lower bound `next_local` uses: only a cursor of the
current generation counts. -/
def floor (c : Checkpoints) : Option Pos → Option Nat
  | some a => if a.generation = c.me.2 then some a.seq else none
  | none => none

def above (bound : Option Nat) (l : Link) : Bool :=
  match bound with
  | some s => decide (s < l.seq)
  | none => true

/-- `Checkpoints::next_local`. -/
def nextLocal (c : Checkpoints) (after : Option Pos) : Option (Pos × Link) :=
  ((c.histories c.me).find? (above (floor c after))).map (fun l => (⟨c.me.1, c.me.2, l.seq⟩, l))

/-! ## The issuer sends only its own chain, from the base or the next link -/

/-- Every link handed to the sender is this owner's, in this generation. -/
theorem sends_own_chain {c : Checkpoints} {after : Option Pos} {p : Pos} {l : Link}
    (h : nextLocal c after = some (p, l)) :
    p.owner = c.me.1 ∧ p.generation = c.me.2 ∧ p.seq = l.seq ∧ l ∈ c.histories c.me := by
  unfold nextLocal at h
  cases hf : (c.histories c.me).find? (above (floor c after)) with
  | none => rw [hf] at h; simp at h
  | some k =>
    rw [hf] at h
    simp only [Option.map, Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨hp, hl⟩ := h
    subst hl
    subst hp
    exact ⟨rfl, rfl, rfl, List.mem_of_find?_eq_some hf⟩

/-- A fresh replica starts at the first link, the full base. -/
theorem fresh_replica_starts_at_base (c : Checkpoints) (base : Link) (rest : List Link)
    (first : c.histories c.me = base :: rest) :
    nextLocal c none = some (⟨c.me.1, c.me.2, base.seq⟩, base) := by
  have pick : (c.histories c.me).find? (above (floor c none)) = some base := by
    simp [first, List.find?, above, floor]
  simp only [nextLocal, pick, Option.map]

/-- Progress recorded in an older issuer generation restarts at the new
generation's base. -/
theorem older_generation_restarts (c : Checkpoints) {a : Pos} (older : a.generation ≠ c.me.2) :
    nextLocal c (some a) = nextLocal c none := by
  simp [nextLocal, floor, older]

theorem find_first {p : Link → Bool} : ∀ {l : List Link} {x : Link},
    l.Pairwise (fun a b => a.seq < b.seq) → l.find? p = some x → ∀ y ∈ l, p y = true → x.seq ≤ y.seq
  | [], x, _, h => by simp at h
  | a :: rest, x, sorted, h => by
    intro y m py
    rw [List.pairwise_cons] at sorted
    cases pa : p a with
    | true =>
      simp only [List.find?, pa] at h
      cases h
      rcases List.mem_cons.mp m with same | later
      · rw [same]; exact Nat.le_refl _
      · exact Nat.le_of_lt (sorted.1 y later)
    | false =>
      simp only [List.find?, pa] at h
      rcases List.mem_cons.mp m with same | later
      · rw [same, pa] at py; cases py
      · exact find_first sorted.2 h y later py

/-- Within the current generation the next turn sends the least link above
the replica's acknowledged position: no link is skipped. -/
theorem next_link_is_least {c : Checkpoints} {a : Pos} {p : Pos} {l : Link} (current : a.generation = c.me.2)
    (sorted : (c.histories c.me).Pairwise (fun x y => x.seq < y.seq)) (h : nextLocal c (some a) = some (p, l)) :
    a.seq < l.seq ∧ ∀ y ∈ c.histories c.me, a.seq < y.seq → l.seq ≤ y.seq := by
  have bound : floor c (some a) = some a.seq := by simp [floor, current]
  unfold nextLocal at h
  rw [bound] at h
  cases hf : (c.histories c.me).find? (above (some a.seq)) with
  | none => rw [hf] at h; simp at h
  | some k =>
    rw [hf] at h
    simp only [Option.map, Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨_, hl⟩ := h
    subst hl
    refine ⟨?_, fun y m lt => find_first sorted hf y m (by simp [above, lt])⟩
    have hit := List.find?_some hf
    simpa [above] using hit

/-! ## A due local checkpoint is synced before it is sent -/

structure Journal where
  failed : Bool
  cps : Checkpoints
  /-- The local links whose `Record::Checkpoint` the owner WAL has synced. -/
  synced : List Link

/-- Every local link in memory is synced while the journal is writable. -/
def Durable (j : Journal) : Prop := j.failed = false → j.cps.histories j.cps.me = j.synced

def addLocal (c : Checkpoints) (l : Link) : Checkpoints :=
  ⟨c.me, fun key => if key = c.me then c.histories c.me ++ [l] else c.histories key⟩

/-- `OwnerJournal::next_checkpoint` with the due local checkpoint `fresh`:
`none` is an I/O error. A failed sync latches the journal with the
unsynced link in memory. -/
def nextCheckpoint (j : Journal) (due : Bool) (fresh : Link) (persists : Bool) (after : Option Pos) :
    Journal × Option (Option (Pos × Link)) :=
  if j.failed = true then (j, none)
  else if due = true then
    if persists = true then
      (⟨false, addLocal j.cps fresh, j.synced ++ [fresh]⟩,
        some (nextLocal (addLocal j.cps fresh) after))
    else (⟨true, addLocal j.cps fresh, j.synced⟩, none)
  else (j, some (nextLocal j.cps after))

theorem addLocal_self (c : Checkpoints) (l : Link) :
    (addLocal c l).histories (addLocal c l).me = c.histories c.me ++ [l] := by
  simp [addLocal]

/-- Whatever the sender receives is a synced link, and the journal stays
durable. -/
theorem sent_link_is_synced {j : Journal} {due persists : Bool} {fresh : Link} {after : Option Pos}
    {p : Pos} {l : Link} (durable : Durable j)
    (h : (nextCheckpoint j due fresh persists after).2 = some (some (p, l))) :
    l ∈ (nextCheckpoint j due fresh persists after).1.synced ∧ Durable (nextCheckpoint j due fresh persists after).1 := by
  cases hf : j.failed with
  | true => simp [nextCheckpoint, hf] at h
  | false =>
    have mem := durable hf
    cases due with
    | false =>
      have result : nextCheckpoint j false fresh persists after = (j, some (nextLocal j.cps after)) := by
        simp [nextCheckpoint, hf]
      rw [result] at h ⊢
      simp only [Option.some.injEq] at h
      show l ∈ j.synced ∧ Durable j
      have own := (sends_own_chain h).2.2.2
      refine ⟨?_, durable⟩
      rw [← mem]
      exact own
    | true =>
      cases persists with
      | false => simp [nextCheckpoint, hf] at h
      | true =>
        have result : nextCheckpoint j true fresh true after =
            (⟨false, addLocal j.cps fresh, j.synced ++ [fresh]⟩, some (nextLocal (addLocal j.cps fresh) after)) := by
          simp [nextCheckpoint, hf]
        rw [result] at h ⊢
        simp only [Option.some.injEq] at h
        show l ∈ j.synced ++ [fresh] ∧ Durable ⟨false, addLocal j.cps fresh, j.synced ++ [fresh]⟩
        have own := (sends_own_chain h).2.2.2
        rw [addLocal_self, mem] at own
        refine ⟨own, fun _ => ?_⟩
        show (addLocal j.cps fresh).histories (addLocal j.cps fresh).me = j.synced ++ [fresh]
        rw [addLocal_self, mem]

/-- After a failed sync, no checkpoint is returned until the journal is
reopened. -/
theorem failed_sync_sends_nothing {j : Journal} {fresh : Link} {after : Option Pos} (hf : j.failed = false) :
    (nextCheckpoint j true fresh false after).2 = none ∧ (nextCheckpoint j true fresh false after).1.failed = true ∧
      ∀ due fresh' persists' after', (nextCheckpoint (nextCheckpoint j true fresh false after).1 due fresh' persists' after').2 = none := by
  refine ⟨by simp [nextCheckpoint, hf], by simp [nextCheckpoint, hf], ?_⟩
  intro due fresh' persists' after'
  simp [nextCheckpoint, hf]

/-! ## Sending and per-peer progress -/

/-- The sender checks of `replicate_checkpoint`. -/
def allowed (issuer owner : Nat) (owners : List Nat) : Bool :=
  decide (owner ≠ issuer) && decide (issuer ∈ owners) && decide (owner ∈ owners)

inductive Reply where
  | acked (seq : Nat)
  | busy
  | other
  deriving DecidableEq, Repr

inductive Turn where
  | invalid
  | done
  | busy
  | advanced (p : Pos)
  deriving DecidableEq, Repr

/-- One replication turn toward `owner`. -/
def turn (issuer owner : Nat) (owners : List Nat) (next : Option Pos) (reply : Reply) : Turn :=
  if allowed issuer owner owners = false then .invalid
  else
    match next with
    | none => .done
    | some p =>
      match reply with
      | .acked s => if s = p.seq then .advanced p else .invalid
      | .busy => .busy
      | .other => .invalid

/-- `checkpoint_lane`'s update of its `after`. -/
def laneStep (after : Option Pos) : Turn → Option Pos
  | .advanced p => some p
  | .busy => none
  | _ => after

/-- Progress advances only to the position just sent to a ranked peer other
than the issuer, and only when that peer acknowledged exactly it. -/
theorem progress_needs_matching_ack {issuer owner : Nat} {owners : List Nat} {next : Option Pos}
    {reply : Reply} {p : Pos} (h : turn issuer owner owners next reply = .advanced p) :
    owner ≠ issuer ∧ issuer ∈ owners ∧ owner ∈ owners ∧ next = some p ∧ reply = .acked p.seq := by
  unfold turn at h
  cases ha : allowed issuer owner owners with
  | false => simp [ha] at h
  | true =>
    have ha' := ha
    simp only [allowed, Bool.and_eq_true, decide_eq_true_eq] at ha'
    obtain ⟨⟨ne, mi⟩, mo⟩ := ha'
    refine ⟨ne, mi, mo, ?_⟩
    rw [ha] at h
    cases hn : next with
    | none => simp [hn] at h
    | some q =>
      cases hr : reply with
      | busy => simp [hn, hr] at h
      | other => simp [hn, hr] at h
      | acked s =>
        by_cases same : s = q.seq
        · simp [hn, hr, same] at h
          subst h
          rw [same]
          exact ⟨rfl, rfl⟩
        · simp [hn, hr, same] at h

/-- An acknowledgement of a different position leaves progress unchanged. -/
theorem other_position_is_not_progress {issuer owner : Nat} {owners : List Nat} {p : Pos} {s : Nat}
    (after : Option Pos) (other : s ≠ p.seq) :
    laneStep after (turn issuer owner owners (some p) (.acked s)) = after := by
  unfold turn
  cases ha : allowed issuer owner owners with
  | false => simp [laneStep]
  | true => simp [laneStep, other]

/-- Per-peer progress: one peer's acknowledgement never moves another
peer's position. -/
def advance (progress : Nat → Option Pos) (owner : Nat) (t : Turn) : Nat → Option Pos :=
  fun peer => if peer = owner then laneStep (progress owner) t else progress peer

theorem other_peer_unchanged (progress : Nat → Option Pos) {owner peer : Nat} (t : Turn) (ne : peer ≠ owner) :
    advance progress owner t peer = progress peer := by
  simp [advance, ne]

/-! ## Mutation controls -/

section Controls

def base0 : Link := ⟨0, none⟩
def delta1 : Link := ⟨1, some 0⟩
def delta2 : Link := ⟨2, some 1⟩

def chain : Checkpoints := ⟨(2, 5), fun key => if key = (2, 5) then [base0, delta1, delta2] else if key = (3, 4) then [⟨7, none⟩] else []⟩

/-- Use the latest delta for a fresh replica. -/
def nextLatest (c : Checkpoints) (after : Option Pos) : Option (Pos × Link) :=
  match after with
  | none => ((c.histories c.me).getLast?).map (fun l => (⟨c.me.1, c.me.2, l.seq⟩, l))
  | some _ => nextLocal c after

/-- Omit the sync: return the due checkpoint whether or not it synced. -/
def nextNoSync (j : Journal) (fresh : Link) (after : Option Pos) : Option (Pos × Link) :=
  nextLocal (addLocal j.cps fresh) after

/-- Send a replica's checkpoint as the issuer's: read another history. -/
def nextFrom (c : Checkpoints) (issuer : Nat × Nat) : Option (Pos × Link) :=
  ((c.histories issuer).head?).map (fun l => (⟨issuer.1, issuer.2, l.seq⟩, l))

/-- Treat any acknowledgement as progress. -/
def turnAnyAck (issuer owner : Nat) (owners : List Nat) (next : Option Pos) (reply : Reply) : Turn :=
  if allowed issuer owner owners = false then .invalid
  else
    match next, reply with
    | none, _ => .done
    | some p, .acked _ => .advanced p
    | some _, .busy => .busy
    | some _, .other => .invalid

/-- One shared position for every replica. -/
def advanceShared (progress : Option Pos) (t : Turn) : Option Pos := laneStep progress t

theorem control_latest_delta :
    (nextLocal chain none).map (fun r => r.2.seq) = some 0 ∧ (nextLatest chain none).map (fun r => r.2.seq) = some 2 := by
  decide

theorem control_omit_sync :
    (nextCheckpoint ⟨false, chain, [base0, delta1, delta2]⟩ true ⟨3, some 2⟩ false (some ⟨2, 5, 2⟩)).2 = none ∧
      nextNoSync ⟨false, chain, [base0, delta1, delta2]⟩ ⟨3, some 2⟩ (some ⟨2, 5, 2⟩) = some (⟨2, 5, 3⟩, ⟨3, some 2⟩) := by
  decide

theorem control_other_replica_ack :
    advance (fun _ => none) 8 (.advanced ⟨2, 5, 2⟩) 9 = none ∧
      (nextLocal chain (advance (fun _ => none) 8 (.advanced ⟨2, 5, 2⟩) 9)).map (fun r => r.2.seq) = some 0 ∧
      (nextLocal chain (advanceShared none (.advanced ⟨2, 5, 2⟩))) = none := by
  decide

theorem control_replica_as_issuer :
    (nextLocal chain none).map (fun r => r.1.owner) = some 2 ∧ (nextFrom chain (3, 4)).map (fun r => r.1.owner) = some 3 := by
  decide

theorem control_other_position :
    turn 2 8 [2, 8, 9] (some ⟨2, 5, 2⟩) (.acked 1) = .invalid ∧
      turnAnyAck 2 8 [2, 8, 9] (some ⟨2, 5, 2⟩) (.acked 1) = .advanced ⟨2, 5, 2⟩ := by
  decide

theorem control_non_owner :
    turn 2 2 [2, 8, 9] (some ⟨2, 5, 2⟩) (.acked 2) = .invalid ∧ turn 2 7 [2, 8, 9] (some ⟨2, 5, 2⟩) (.acked 2) = .invalid := by
  decide

end Controls

end Logkeeper.Feed.CheckpointSend
