namespace Logkeeper.Feed.ViewChain

/-! LKVIEW-CHAIN: signed directory publication and following.

A projection of `ViewFollower::{propose_observing,refresh_observing,read}`
and `apply` in `proto/src/directory/view_chain.rs`, of `SignedView::{sign,verify,
decode,link}` in `proto/src/directory/view/codec.rs`, and of the conditional object
operations (`put_if` with `Absent` or `Matches`, `get_if_changed`) that
`net/src/s3_objects.rs` implements.

A `Link` is an epoch and a digest. A delta's link is its epoch and `digest`
of its signed bytes. `certified d` is `verify_node` of the proposer's keeper
certificate for the scope's cell; the scope comparison of
`SignedView::verify` and the epoch comparison of `read` are explicit. The
changes, signing time and snapshot are folded into `body`; the view
transition checks of `ViewSnapshot::apply` are outside the projection.
`SignedView::sign` and `decode` only produce deltas whose epoch is the
predecessor's plus one, so a record stored at epoch `e` is indexed by its
own epoch (`Indexed`). -/

abbrev Link := Nat × Nat

structure Delta where
  scope : Nat
  epoch : Nat
  previous : Link
  proposer : Nat
  body : Nat
  deriving DecidableEq, Repr

structure Env where
  scope : Nat
  digest : Delta → Nat
  certified : Delta → Bool

/-- `SignedView::link`. -/
def Env.link (env : Env) (d : Delta) : Link := (d.epoch, env.digest d)

/-- `read(epoch)`: `SignedView::verify` for this scope and the epoch check. -/
def Env.verify (env : Env) (e : Nat) (d : Delta) : Bool :=
  decide (d.scope = env.scope) && decide (d.epoch = e) && env.certified d

theorem verify_binds_scope_and_epoch {env : Env} {e : Nat} {d : Delta} (ok : env.verify e d = true) :
    d.scope = env.scope ∧ d.epoch = e ∧ env.certified d = true := by
  unfold Env.verify at ok
  simp only [Bool.and_eq_true, decide_eq_true_eq] at ok
  exact ⟨ok.1.1, ok.1.2, ok.2⟩

/-! ## Publication -/

/-- The directory objects: create-only deltas by epoch and the head. -/
structure Store where
  records : Nat → Option Delta
  head : Link

/-- `put_if(delta_key(e), Absent)`. -/
def create (s : Store) (e : Nat) (d : Delta) : Store :=
  if (s.records e).isSome = true then s else ⟨fun k => if k = e then some d else s.records k, s.head⟩

/-- `put_if(head_key, Matches(tag))`. -/
def casHead (s : Store) (expected next : Link) : Store :=
  if s.head = expected then ⟨s.records, next⟩ else s

theorem create_keeps {s : Store} {e : Nat} {c : Delta} {k : Nat} {d : Delta} (stored : s.records k = some d) :
    (create s e c).records k = some d := by
  unfold create
  by_cases p : (s.records e).isSome = true
  · rewrite [if_pos p]
    exact stored
  · rewrite [if_neg p]
    show (if k = e then some c else s.records k) = some d
    by_cases ke : k = e
    · rewrite [ke] at stored
      rewrite [stored] at p
      exact (p rfl).elim
    · rewrite [if_neg ke]
      exact stored

/-- A conditional create fixes the only candidate for its epoch: once a
delta is stored there, no later create replaces it. -/
theorem create_fixes_the_candidate {s : Store} {e : Nat} {c d : Delta} (stored : s.records e = some d) :
    (create s e c).records e = some d :=
  create_keeps stored

theorem create_stages {s : Store} {e : Nat} {c : Delta} (absent : s.records e = none) :
    (create s e c).records e = some c := by
  unfold create
  have p : ¬ (s.records e).isSome = true := by
    rewrite [absent]
    simp
  rewrite [if_neg p]
  show (if e = e then some c else s.records e) = some c
  rewrite [if_pos rfl]
  rfl

theorem create_head (s : Store) (e : Nat) (c : Delta) : (create s e c).head = s.head := by
  unfold create
  by_cases p : (s.records e).isSome = true
  · rewrite [if_pos p]
    rfl
  · rewrite [if_neg p]
    rfl

def Indexed (s : Store) : Prop := ∀ k d, s.records k = some d → d.epoch = k

theorem create_indexed {s : Store} {e : Nat} {c : Delta} (ix : Indexed s) (epochOk : c.epoch = e) :
    Indexed (create s e c) := by
  intro k d stored
  unfold create at stored
  by_cases p : (s.records e).isSome = true
  · rewrite [if_pos p] at stored
    exact ix k d stored
  · rewrite [if_neg p] at stored
    change (if k = e then some c else s.records k) = some d at stored
    by_cases ke : k = e
    · rewrite [if_pos ke] at stored
      cases stored
      rewrite [epochOk]
      exact ke.symm
    · rewrite [if_neg ke] at stored
      exact ix k d stored

/-- The head names the record stored at its epoch (epoch zero is the empty
directory). -/
def Env.published (env : Env) (s : Store) : Bool :=
  match s.records s.head.1 with
  | some d => decide (env.link d = s.head)
  | none => decide (s.head.1 = 0)

/-- `propose_observing` at the follower's base: create the signed candidate
for `base + 1`, adopt whichever delta won that epoch, then CAS the head from
the base to the winner's link. -/
def Env.propose (env : Env) (s : Store) (base : Link) (c : Delta) : Store :=
  casHead (create s (base.1 + 1) c) base (env.link (((create s (base.1 + 1) c).records (base.1 + 1)).getD c))

/-- A CAS at the base publishes the winning delta of the next epoch, and the
head never names an epoch before its signed delta exists. -/
theorem propose_publishes {env : Env} {s : Store} {base : Link} {c : Delta}
    (ix : Indexed s) (epochOk : c.epoch = base.1 + 1) (atBase : s.head = base) :
    env.published (env.propose s base c) = true ∧
      ∃ w, (env.propose s base c).records (base.1 + 1) = some w ∧ (env.propose s base c).head = env.link w := by
  have staged : ∃ w, (create s (base.1 + 1) c).records (base.1 + 1) = some w := by
    cases hr : s.records (base.1 + 1) with
    | none => exact ⟨c, create_stages hr⟩
    | some w => exact ⟨w, create_keeps hr⟩
  obtain ⟨w, hw⟩ := staged
  have we : w.epoch = base.1 + 1 := create_indexed ix epochOk (base.1 + 1) w hw
  have headIs : (create s (base.1 + 1) c).head = base := (create_head s (base.1 + 1) c).trans atBase
  have result : env.propose s base c = ⟨(create s (base.1 + 1) c).records, env.link w⟩ := by
    unfold Env.propose casHead
    rewrite [hw, if_pos headIs]
    rfl
  have hl : (env.link w).1 = base.1 + 1 := we
  rewrite [result]
  refine ⟨?_, w, hw, rfl⟩
  simp [Env.published, hl, hw]

/-- Any proposer completes a crashed proposer's publication: when a signed
delta is already staged at the next epoch and the head is still at the base,
the head CAS publishes that delta, whatever this proposer's own candidate. -/
theorem helper_completes_publication {env : Env} {s : Store} {base : Link} {c w : Delta}
    (staged : s.records (base.1 + 1) = some w) (atBase : s.head = base) :
    (env.propose s base c).head = env.link w ∧ (env.propose s base c).records = s.records := by
  have kept : create s (base.1 + 1) c = s := by
    unfold create
    rewrite [staged]
    exact if_pos rfl
  unfold Env.propose
  rewrite [kept, staged]
  unfold casHead
  rewrite [if_pos atBase]
  exact ⟨rfl, rfl⟩

/-! ## Following -/

/-- One `read` and `apply` on `tip`: the next epoch's delta, verified for this
scope and epoch, naming exactly `tip` as its predecessor. -/
def Env.next (env : Env) (records : Nat → Option Delta) (tip : Link) : Option Link :=
  match records (tip.1 + 1) with
  | some d => if env.verify (tip.1 + 1) d = true ∧ d.previous = tip then some (env.link d) else none
  | none => none

/-- Apply `n` successive epochs, failing as a whole on the first refusal. -/
def Env.follow (env : Env) (records : Nat → Option Delta) : Nat → Link → Option (List Link)
  | 0, _ => some []
  | n + 1, tip =>
    match env.next records tip with
    | some l => (env.follow records n l).map (l :: ·)
    | none => none

/-- Each link is the verified delta of the next epoch in this scope, naming
the previous link. -/
def Env.Chained (env : Env) (records : Nat → Option Delta) : Link → List Link → Prop
  | _, [] => True
  | tip, l :: rest =>
    (∃ d, records (tip.1 + 1) = some d ∧ d.scope = env.scope ∧ d.epoch = tip.1 + 1 ∧ d.previous = tip ∧
      env.link d = l) ∧ env.Chained records l rest

theorem next_some {env : Env} {records : Nat → Option Delta} {tip l : Link}
    (h : env.next records tip = some l) :
    ∃ d, records (tip.1 + 1) = some d ∧ d.scope = env.scope ∧ d.epoch = tip.1 + 1 ∧ d.previous = tip ∧
      env.link d = l := by
  cases hr : records (tip.1 + 1) with
  | none => simp [Env.next, hr] at h
  | some d =>
    simp only [Env.next, hr] at h
    by_cases c : env.verify (tip.1 + 1) d = true ∧ d.previous = tip
    · rewrite [if_pos c] at h
      cases h
      obtain ⟨sc, ep, _⟩ := verify_binds_scope_and_epoch c.1
      exact ⟨d, rfl, sc, ep, c.2, rfl⟩
    · rewrite [if_neg c] at h
      cases h

theorem follow_chained {env : Env} {records : Nat → Option Delta} :
    ∀ (n : Nat) (tip : Link) (ls : List Link), env.follow records n tip = some ls →
      ls.length = n ∧ env.Chained records tip ls := by
  intro n
  induction n with
  | zero =>
    intro tip ls h
    simp [Env.follow] at h
    subst h
    exact ⟨rfl, trivial⟩
  | succ n ih =>
    intro tip ls h
    cases hn : env.next records tip with
    | none => simp [Env.follow, hn] at h
    | some l =>
      simp only [Env.follow, hn] at h
      cases hf : env.follow records n l with
      | none =>
        rewrite [hf] at h
        simp at h
      | some rest =>
        rewrite [hf] at h
        simp at h
        subst h
        obtain ⟨len, chain⟩ := ih l rest hf
        exact ⟨by simp [len], And.intro (next_some hn) chain⟩

/-- `refresh` starts a new follower (`tip` at epoch zero) from the published
snapshot anchor and a live follower from its own tip. -/
def startOf (tip anchor : Link) : Link := if tip.1 = 0 ∧ anchor.1 ≠ 0 then anchor else tip

/-- At most one snapshot interval of deltas per turn. -/
def turn (start target : Link) : Nat := min target.1 (start.1 + 64) - start.1

/-- The snapshot record named by the anchor verifies and has that link. -/
def Env.anchorOk (env : Env) (records : Nat → Option Delta) (anchor : Link) : Bool :=
  match records anchor.1 with
  | some d => env.verify anchor.1 d && decide (env.link d = anchor)
  | none => false

/-- One `refresh_observing` turn: `tagMatches` is an `Unchanged` reply to
`get_if_changed`; `target` and `anchor` decode from the head. `none` is an
error that installs nothing; `some` is the link the follower installs. -/
def Env.refresh (env : Env) (records : Nat → Option Delta) (tagMatches : Bool) (tip anchor target : Link) :
    Option Link :=
  if tagMatches = true then some tip
  else if target.1 < tip.1 then none
  else if target = tip then some tip
  else if tip.1 = 0 ∧ anchor.1 ≠ 0 ∧ env.anchorOk records anchor = false then none
  else
    match env.follow records (turn (startOf tip anchor) target) (startOf tip anchor) with
    | some ls =>
      if (ls.getLastD (startOf tip anchor)).1 = target.1 ∧ ls.getLastD (startOf tip anchor) ≠ target then none
      else some (ls.getLastD (startOf tip anchor))
    | none => none

/-- Delta reads in one turn. -/
def deltaReads (tagMatches : Bool) (tip anchor target : Link) : Nat :=
  if tagMatches = true then 0 else turn (startOf tip anchor) target

/-- An unchanged head requires only the conditional read. -/
theorem unchanged_head_reads_nothing {env : Env} {records : Nat → Option Delta} {tip anchor target : Link} :
    env.refresh records true tip anchor target = some tip ∧ deltaReads true tip anchor target = 0 :=
  ⟨by simp [Env.refresh], by simp [deltaReads]⟩

/-- A live follower never skips to a snapshot. -/
theorem live_follower_starts_at_its_tip {tip anchor : Link} (live : tip.1 ≠ 0) : startOf tip anchor = tip := by
  unfold startOf
  exact if_neg (fun c => live c.1)

/-- Whatever a turn installs is either the unchanged tip, or the end of a
run of at most one snapshot interval of verified deltas, each naming its
immediate predecessor, starting at the live tip or at a verified snapshot
anchor; a turn that reaches the head's epoch installs exactly the head. A
failed read, verification or predecessor check installs nothing. -/
theorem refresh_follows_the_chain {env : Env} {records : Nat → Option Delta} {tagMatches : Bool}
    {tip anchor target tip' : Link} (h : env.refresh records tagMatches tip anchor target = some tip') :
    tip' = tip ∨
      ∃ ls, env.Chained records (startOf tip anchor) ls ∧ ls.length ≤ 64 ∧
        tip' = ls.getLastD (startOf tip anchor) ∧
        (startOf tip anchor = tip ∨ env.anchorOk records anchor = true) ∧
        (tip'.1 = target.1 → tip' = target) := by
  unfold Env.refresh at h
  split at h
  · cases h
    exact Or.inl rfl
  · split at h
    · cases h
    · split at h
      · cases h
        exact Or.inl rfl
      · split at h
        · cases h
        · rename_i anchored
          cases hf : env.follow records (turn (startOf tip anchor) target) (startOf tip anchor) with
          | none =>
            simp [hf] at h
          | some ls =>
            simp only [hf] at h
            obtain ⟨len, chain⟩ := follow_chained _ _ _ hf
            have origin : startOf tip anchor = tip ∨ env.anchorOk records anchor = true := by
              by_cases fresh : tip.1 = 0 ∧ anchor.1 ≠ 0
              · right
                cases ok : env.anchorOk records anchor with
                | false => exact (anchored ⟨fresh.1, fresh.2, ok⟩).elim
                | true => rfl
              · left
                unfold startOf
                exact if_neg fresh
            split at h
            · cases h
            · rename_i caught
              cases h
              refine Or.inr ⟨ls, chain, ?_, rfl, origin, ?_⟩
              · rewrite [len]
                unfold turn
                omega
              · intro reached
                exact Decidable.byContradiction (fun ne => caught ⟨reached, ne⟩)

/-! ## Mutation controls -/

section Controls

def env0 : Env := ⟨1, fun d => d.body, fun _ => true⟩

def w1 : Delta := ⟨1, 1, (0, 0), 7, 11⟩
def c1 : Delta := ⟨1, 1, (0, 0), 8, 12⟩

def empty : Store := ⟨fun _ => none, (0, 0)⟩
def staged1 : Store := ⟨fun k => if k = 1 then some w1 else none, (0, 0)⟩
def published1 : Store := ⟨fun k => if k = 1 then some w1 else none, (1, 11)⟩

/-- Overwrite a staged delta after losing the create. -/
def createOverwrite (s : Store) (e : Nat) (d : Delta) : Store :=
  ⟨fun k => if k = e then some d else s.records k, s.head⟩

/-- Publish the head before creating the signed delta, then crash. -/
def publishFirst (env : Env) (s : Store) (base : Link) (c : Delta) : Store :=
  casHead s base (env.link c)

/-- Accept another scope's keeper certificate. -/
def verifyAnyScope (env : Env) (e : Nat) (d : Delta) : Bool :=
  decide (d.epoch = e) && env.certified d

/-- Accept a delta naming the wrong predecessor. -/
def nextAnyPredecessor (env : Env) (records : Nat → Option Delta) (tip : Link) : Option Link :=
  match records (tip.1 + 1) with
  | some d => if env.verify (tip.1 + 1) d = true then some (env.link d) else none
  | none => none

/-- Follow a live view by skipping to a newer snapshot. -/
def startSkipping (tip anchor : Link) : Link := if tip.1 < anchor.1 then anchor else tip

/-- Fetch a delta on an unchanged head. -/
def readsAlways (tip anchor target : Link) : Nat := 1 + turn (startOf tip anchor) target

theorem control_overwrite :
    env0.published (createOverwrite published1 1 c1) = false ∧
      env0.published (create published1 1 c1) = true := by
  decide

theorem control_publish_first :
    env0.published (publishFirst env0 empty (0, 0) c1) = false ∧
      env0.published (env0.propose empty (0, 0) c1) = true := by
  decide

theorem control_helper_publishes :
    (env0.propose staged1 (0, 0) c1).head = (1, 11) := by
  decide

theorem control_other_scope :
    env0.verify 1 ⟨2, 1, (0, 0), 7, 11⟩ = false ∧ verifyAnyScope env0 1 ⟨2, 1, (0, 0), 7, 11⟩ = true := by
  decide

theorem control_wrong_predecessor :
    env0.next (fun k => if k = 2 then some ⟨1, 2, (1, 99), 7, 13⟩ else none) (1, 11) = none ∧
      nextAnyPredecessor env0 (fun k => if k = 2 then some ⟨1, 2, (1, 99), 7, 13⟩ else none) (1, 11) =
        some (2, 13) := by
  decide

theorem control_skip_to_snapshot :
    startOf (5, 50) (64, 640) = (5, 50) ∧ startSkipping (5, 50) (64, 640) = (64, 640) := by
  decide

theorem control_unchanged_head :
    deltaReads true (5, 50) (0, 0) (5, 50) = 0 ∧ readsAlways (5, 50) (0, 0) (5, 50) = 1 := by
  decide

end Controls

end Logkeeper.Feed.ViewChain
