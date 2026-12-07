namespace Logkeeper.Feed.ReopenFence

/-! LKVIEW-REOPEN-FENCE: recover the source identity before following the
directory.

A projection of `SourceLeases` in `keeper/src/store/source_lease.rs`, of
`SegmentStore::install_source_lease` in `keeper/src/store.rs`, and of
`refresh_source_view` and `fence_departed` in `server/src/membership.rs`.

A `Source` is a `SourceIncarnation`: its keeper and its incarnation. A
`Slot` is one scope's lease slot: `disk` is the durable record that
`persist` publishes (an atomic rename after sync), and `state` is the loaded
in-memory permission. A lease is reduced to its member, its store generation,
its renewal time and whether it assigns at the install instant. The
monotonic deadline and the expiry check of `current` only remove authority
further and are outside the projection. -/

abbrev Source := Nat × Nat

structure Lease where
  member : Source
  generation : Nat
  renewed : Nat
  assigns : Bool
  deriving DecidableEq, Repr

inductive Permission where
  | recovered
  | observed
  | active (lease : Lease)
  | revoked
  | failed
  deriving DecidableEq, Repr

structure Numbering where
  source : Source
  permission : Permission
  deriving DecidableEq, Repr

structure Slot where
  disk : Option Source
  state : Option Numbering
  deriving DecidableEq, Repr

/-- The incarnation that may number new source positions now: only an
`Active` permission grants it (`SourceLeases::current`). -/
def authority : Option Numbering → Option Source
  | some ⟨s, .active _⟩ => some s
  | _ => none

/-! ## The durable record -/

/-- The bytes of a persisted lease record: the scope binding digest, the
keeper, the store (WAL) generation and the incarnation. -/
structure Record where
  binding : Nat
  keeper : Nat
  generation : Nat
  incarnation : Nat
  deriving DecidableEq, Repr

/-- `SourceLeases::read`. The outer `none` is the corrupt-record error. -/
def decode (binding keeper generation : Nat) : Option Record → Option (Option Source)
  | none => some none
  | some r =>
    if r.binding = binding ∧ r.keeper = keeper ∧ r.generation = generation ∧ r.incarnation ≠ 0 then
      some (some (keeper, r.incarnation))
    else none

theorem decode_some (binding keeper generation : Nat) (r : Record) :
    decode binding keeper generation (some r) =
      if r.binding = binding ∧ r.keeper = keeper ∧ r.generation = generation ∧ r.incarnation ≠ 0 then
        some (some (keeper, r.incarnation))
      else none := rfl

/-- A record bound to another scope is refused. -/
theorem decode_rejects_other_scope {binding keeper generation : Nat} {r : Record}
    (other : r.binding ≠ binding) : decode binding keeper generation (some r) = none := by
  have refused : ¬ (r.binding = binding ∧ r.keeper = keeper ∧ r.generation = generation ∧
      r.incarnation ≠ 0) := fun h => other h.1
  rewrite [decode_some, if_neg refused]
  rfl

/-- A record bound to another store (WAL) generation is refused. -/
theorem decode_rejects_other_generation {binding keeper generation : Nat} {r : Record}
    (other : r.generation ≠ generation) : decode binding keeper generation (some r) = none := by
  have refused : ¬ (r.binding = binding ∧ r.keeper = keeper ∧ r.generation = generation ∧
      r.incarnation ≠ 0) := fun h => other h.2.2.1
  rewrite [decode_some, if_neg refused]
  rfl

/-- Reopening loads only the recorded identity, as `Recovered`. -/
def reopen (disk : Option Source) : Slot :=
  ⟨disk, disk.map (fun s => ⟨s, .recovered⟩)⟩

/-- A reopen restores no numbering authority. -/
theorem reopen_has_no_authority (disk : Option Source) : authority (reopen disk).state = none := by
  cases disk with
  | none => rfl
  | some _ => rfl

/-! ## Installing, observing and revoking -/

/-- Persist a new identity, then activate it. A failed publication leaves
the record unchanged and poisons the slot. -/
def activate (persistOk : Bool) (slot : Slot) (l : Lease) : Bool × Slot :=
  if persistOk then (true, ⟨some l.member, some ⟨l.member, .active l⟩⟩)
  else (false, ⟨slot.disk, some ⟨l.member, .failed⟩⟩)

/-- Install over the same incarnation: only an `Observed` recovery or a
strictly newer renewal of an active lease activates; a `Recovered` or
`Revoked` identity is refused. -/
def renewSame (slot : Slot) (l : Lease) : Permission → Bool × Slot
  | .observed => (true, ⟨slot.disk, some ⟨l.member, .active l⟩⟩)
  | .active a =>
    if a = l then (true, slot)
    else if l.renewed ≤ a.renewed then (false, slot)
    else (true, ⟨slot.disk, some ⟨l.member, .active l⟩⟩)
  | _ => (false, slot)

def installAt (persistOk : Bool) (slot : Slot) (l : Lease) : Option Numbering → Bool × Slot
  | none => activate persistOk slot l
  | some ⟨src, perm⟩ =>
    if perm = .failed then (false, slot)
    else if l.member.2 < src.2 then (false, slot)
    else if src = l.member then renewSame slot l perm
    else activate persistOk slot l

/-- `SourceLeases::install`. -/
def install (persistOk : Bool) (slot : Slot) (l : Lease) : Bool × Slot :=
  if l.member.2 = 0 ∨ l.assigns = false then (false, slot)
  else installAt persistOk slot l slot.state

/-- `SegmentStore::install_source_lease`: the lease must name this store's
keeper and its current WAL generation. -/
def storeInstall (keeper generation : Nat) (persistOk : Bool) (slot : Slot) (l : Lease) : Bool × Slot :=
  if l.member.1 ≠ keeper ∨ l.generation ≠ generation then (false, slot)
  else install persistOk slot l

/-- `SourceLeases::observe`. -/
def observe (slot : Slot) (s : Source) : Slot :=
  match slot.state with
  | some ⟨src, .recovered⟩ => if src = s then ⟨slot.disk, some ⟨s, .observed⟩⟩ else slot
  | _ => slot

/-- `SourceLeases::revoke`. -/
def revoke (slot : Slot) (s : Source) : Slot :=
  match slot.state with
  | some ⟨src, perm⟩ => if src = s ∧ perm ≠ .failed then ⟨slot.disk, some ⟨s, .revoked⟩⟩ else slot
  | none => slot

theorem activate_true (slot : Slot) (l : Lease) :
    activate true slot l = (true, ⟨some l.member, some ⟨l.member, .active l⟩⟩) := rfl

theorem activate_false (slot : Slot) (l : Lease) :
    activate false slot l = (false, ⟨slot.disk, some ⟨l.member, .failed⟩⟩) := rfl

theorem renewSame_active (slot : Slot) (l a : Lease) :
    renewSame slot l (.active a) =
      if a = l then (true, slot)
      else if l.renewed ≤ a.renewed then (false, slot)
      else (true, ⟨slot.disk, some ⟨l.member, .active l⟩⟩) := rfl

theorem installAt_none (persistOk : Bool) (slot : Slot) (l : Lease) :
    installAt persistOk slot l none = activate persistOk slot l := rfl

theorem installAt_some (persistOk : Bool) (slot : Slot) (l : Lease) (src : Source) (perm : Permission) :
    installAt persistOk slot l (some ⟨src, perm⟩) =
      if perm = .failed then (false, slot)
      else if l.member.2 < src.2 then (false, slot)
      else if src = l.member then renewSame slot l perm
      else activate persistOk slot l := rfl

theorem install_some (persistOk : Bool) (disk : Option Source) (n : Numbering) (l : Lease) :
    install persistOk ⟨disk, some n⟩ l =
      if l.member.2 = 0 ∨ l.assigns = false then (false, ⟨disk, some n⟩)
      else installAt persistOk ⟨disk, some n⟩ l (some n) := rfl

theorem install_eq (persistOk : Bool) (slot : Slot) (l : Lease) :
    install persistOk slot l =
      if l.member.2 = 0 ∨ l.assigns = false then (false, slot)
      else installAt persistOk slot l slot.state := rfl

theorem storeInstall_eq (keeper generation : Nat) (persistOk : Bool) (slot : Slot) (l : Lease) :
    storeInstall keeper generation persistOk slot l =
      if l.member.1 ≠ keeper ∨ l.generation ≠ generation then (false, slot)
      else install persistOk slot l := rfl

theorem observe_recovered (disk : Option Source) (src s : Source) :
    observe ⟨disk, some ⟨src, .recovered⟩⟩ s =
      if src = s then ⟨disk, some ⟨s, .observed⟩⟩ else ⟨disk, some ⟨src, .recovered⟩⟩ := rfl

theorem revoke_some (disk : Option Source) (src : Source) (perm : Permission) (s : Source) :
    revoke ⟨disk, some ⟨src, perm⟩⟩ s =
      if src = s ∧ perm ≠ .failed then ⟨disk, some ⟨s, .revoked⟩⟩ else ⟨disk, some ⟨src, perm⟩⟩ := rfl

theorem recovered_ne_failed : Permission.recovered ≠ .failed := by intro h; cases h
theorem observed_ne_failed : Permission.observed ≠ .failed := by intro h; cases h
theorem revoked_ne_failed : Permission.revoked ≠ .failed := by intro h; cases h
theorem active_ne_failed (a : Lease) : Permission.active a ≠ .failed := by intro h; cases h

/-! ## Sync before authority -/

/-- Every loaded, non-poisoned identity is the durable record. -/
def Durable (slot : Slot) : Prop :=
  ∀ n, slot.state = some n → n.permission ≠ .failed → slot.disk = some n.source

theorem durable_with {disk : Option Source} {s : Source} {perm : Permission}
    (onDisk : disk = some s) : Durable ⟨disk, some ⟨s, perm⟩⟩ := by
  intro n held _
  have e : n = ⟨s, perm⟩ := (Option.some.inj held).symm
  subst e
  exact onDisk

theorem durable_failed {disk : Option Source} {s : Source} : Durable ⟨disk, some ⟨s, .failed⟩⟩ := by
  intro n held notFailed
  have e : n = ⟨s, .failed⟩ := (Option.some.inj held).symm
  subst e
  exact absurd rfl notFailed

theorem durable_empty {disk : Option Source} : Durable ⟨disk, none⟩ := by
  intro n held _
  cases held

theorem reopen_durable (disk : Option Source) : Durable (reopen disk) := by
  cases disk with
  | none => exact durable_empty
  | some s => exact durable_with (s := s) (perm := .recovered) rfl

theorem activate_durable {persistOk : Bool} {slot : Slot} {l : Lease} :
    Durable (activate persistOk slot l).2 := by
  cases persistOk with
  | true =>
    rewrite [activate_true]
    exact durable_with (s := l.member) (perm := .active l) rfl
  | false =>
    rewrite [activate_false]
    exact durable_failed

theorem renewSame_durable {slot : Slot} {l : Lease} (durable : Durable slot)
    (onDisk : slot.disk = some l.member) (perm : Permission) : Durable (renewSame slot l perm).2 := by
  cases perm with
  | observed => exact durable_with (s := l.member) (perm := .active l) onDisk
  | active a =>
    rewrite [renewSame_active]
    by_cases same : a = l
    · rewrite [if_pos same]; exact durable
    · rewrite [if_neg same]
      by_cases stale : l.renewed ≤ a.renewed
      · rewrite [if_pos stale]; exact durable
      · rewrite [if_neg stale]
        exact durable_with (s := l.member) (perm := .active l) onDisk
  | recovered => exact durable
  | revoked => exact durable
  | failed => exact durable

/-- Installing preserves that every live identity is durably recorded. -/
theorem install_durable {persistOk : Bool} {slot : Slot} {l : Lease} (durable : Durable slot) :
    Durable (install persistOk slot l).2 := by
  rewrite [install_eq]
  by_cases refused : l.member.2 = 0 ∨ l.assigns = false
  · rewrite [if_pos refused]; exact durable
  · rewrite [if_neg refused]
    cases stored : slot.state with
    | none => rewrite [installAt_none]; exact activate_durable
    | some p =>
      cases p with
      | mk src perm =>
        rewrite [installAt_some]
        by_cases broken : perm = .failed
        · rewrite [if_pos broken]; exact durable
        · rewrite [if_neg broken]
          by_cases older : l.member.2 < src.2
          · rewrite [if_pos older]; exact durable
          · rewrite [if_neg older]
            by_cases mine : src = l.member
            · rewrite [if_pos mine]
              apply renewSame_durable durable
              rewrite [← mine]
              exact durable ⟨src, perm⟩ stored broken
            · rewrite [if_neg mine]; exact activate_durable

theorem storeInstall_durable {keeper generation : Nat} {persistOk : Bool} {slot : Slot} {l : Lease}
    (durable : Durable slot) : Durable (storeInstall keeper generation persistOk slot l).2 := by
  rewrite [storeInstall_eq]
  by_cases refused : l.member.1 ≠ keeper ∨ l.generation ≠ generation
  · rewrite [if_pos refused]; exact durable
  · rewrite [if_neg refused]; exact install_durable durable

theorem observe_durable {slot : Slot} {s : Source} (durable : Durable slot) : Durable (observe slot s) := by
  cases slot with
  | mk disk state =>
    cases state with
    | none => exact durable
    | some n =>
      cases n with
      | mk src perm =>
        cases perm with
        | recovered =>
          rewrite [observe_recovered]
          by_cases mine : src = s
          · rewrite [if_pos mine]
            apply durable_with
            rewrite [← mine]
            exact durable ⟨src, .recovered⟩ rfl recovered_ne_failed
          · rewrite [if_neg mine]; exact durable
        | observed => exact durable
        | active _ => exact durable
        | revoked => exact durable
        | failed => exact durable

theorem revoke_durable {slot : Slot} {s : Source} (durable : Durable slot) : Durable (revoke slot s) := by
  cases slot with
  | mk disk state =>
    cases state with
    | none => exact durable
    | some n =>
      cases n with
      | mk src perm =>
        rewrite [revoke_some]
        by_cases hit : src = s ∧ perm ≠ .failed
        · rewrite [if_pos hit]
          apply durable_with
          rewrite [← hit.1]
          exact durable ⟨src, perm⟩ rfl hit.2
        · rewrite [if_neg hit]; exact durable

/-- An identity with numbering authority is the durable record. -/
theorem authority_is_durable {slot : Slot} {s : Source} (durable : Durable slot)
    (held : authority slot.state = some s) : slot.disk = some s := by
  cases stored : slot.state with
  | none => rewrite [stored] at held; cases held
  | some n =>
    rewrite [stored] at held
    cases n with
    | mk src perm =>
      cases perm with
      | active a =>
        have e : src = s := Option.some.inj held
        rewrite [← e]
        exact durable ⟨src, .active a⟩ stored (active_ne_failed a)
      | recovered => cases held
      | observed => cases held
      | revoked => cases held
      | failed => cases held

/-- The local lease operations, in any order. -/
inductive Op where
  | install (keeper generation : Nat) (persistOk : Bool) (l : Lease)
  | observe (s : Source)
  | revoke (s : Source)

def step (slot : Slot) : Op → Slot
  | .install keeper generation persistOk l => (storeInstall keeper generation persistOk slot l).2
  | .observe s => observe slot s
  | .revoke s => revoke slot s

def run (slot : Slot) : List Op → Slot
  | [] => slot
  | op :: ops => run (step slot op) ops

theorem step_durable {slot : Slot} (durable : Durable slot) (op : Op) : Durable (step slot op) := by
  cases op with
  | install keeper generation persistOk l => exact storeInstall_durable durable
  | observe s => exact observe_durable durable
  | revoke s => exact revoke_durable durable

theorem run_durable {slot : Slot} (durable : Durable slot) (ops : List Op) : Durable (run slot ops) := by
  induction ops generalizing slot with
  | nil => exact durable
  | cons op ops ih => exact ih (step_durable durable op)

/-- Sync before authority: after a reopen and any sequence of local lease
operations, an incarnation with numbering authority is exactly the durably
recorded incarnation, so a crash recovers it. -/
theorem reopened_authority_is_recorded (disk : Option Source) (ops : List Op) {s : Source}
    (held : authority (run (reopen disk) ops).state = some s) : (run (reopen disk) ops).disk = some s :=
  authority_is_durable (run_durable (reopen_durable disk) ops) held

/-- The store refuses a lease for another WAL generation. -/
theorem storeInstall_rejects_other_generation {keeper generation : Nat} {persistOk : Bool} {slot : Slot}
    {l : Lease} (other : l.generation ≠ generation) :
    storeInstall keeper generation persistOk slot l = (false, slot) := by
  rewrite [storeInstall_eq,
    if_pos (show l.member.1 ≠ keeper ∨ l.generation ≠ generation from Or.inr other)]
  rfl

/-- A recovered identity cannot be reinstalled before it is observed. -/
theorem install_recovered_refused {persistOk : Bool} {disk : Option Source} {l : Lease} :
    (install persistOk ⟨disk, some ⟨l.member, .recovered⟩⟩ l).1 = false := by
  rewrite [install_some]
  by_cases refused : l.member.2 = 0 ∨ l.assigns = false
  · rewrite [if_pos refused]; rfl
  · rewrite [if_neg refused, installAt_some, if_neg recovered_ne_failed,
      if_neg (Nat.lt_irrefl l.member.2), if_pos (rfl : l.member = l.member)]
    rfl

/-- A revoked identity is never reinstalled. -/
theorem install_revoked_refused {persistOk : Bool} {disk : Option Source} {l : Lease} :
    (install persistOk ⟨disk, some ⟨l.member, .revoked⟩⟩ l).1 = false := by
  rewrite [install_some]
  by_cases refused : l.member.2 = 0 ∨ l.assigns = false
  · rewrite [if_pos refused]; rfl
  · rewrite [if_neg refused, installAt_some, if_neg revoked_ne_failed,
      if_neg (Nat.lt_irrefl l.member.2), if_pos (rfl : l.member = l.member)]
    rfl

/-- An observed member gains numbering authority only through a successful
renewal installed for it. -/
theorem renewal_activates_observed {persistOk : Bool} {disk : Option Source} {l : Lease}
    (nonzero : l.member.2 ≠ 0) (assigns : l.assigns = true) :
    install persistOk ⟨disk, some ⟨l.member, .observed⟩⟩ l = (true, ⟨disk, some ⟨l.member, .active l⟩⟩) := by
  have notRefused : ¬ (l.member.2 = 0 ∨ l.assigns = false) := by
    intro h
    cases h with
    | inl zero => exact nonzero zero
    | inr off => rewrite [assigns] at off; cases off
  rewrite [install_some, if_neg notRefused, installAt_some, if_neg observed_ne_failed,
    if_neg (Nat.lt_irrefl l.member.2), if_pos (rfl : l.member = l.member)]
  rfl

/-! ## Following the directory -/

/-- The recovered identity is consulted only while no incarnation is
installed in this process (`recorded_source_lease`). -/
def recovered (installed : Option Source) (slot : Slot) : Option Source :=
  match installed with
  | none => slot.state.map (·.source)
  | some _ => none

def candidate (installed recov : Option Source) : Option Source :=
  match installed with
  | some s => some s
  | none => recov

/-- `fence_departed`, run before the verified prefix becomes current. -/
def fence (members : List Source) (installed : Option Source) (slot : Slot) (recov : Option Source) :
    Option Source × Slot :=
  match candidate installed recov with
  | some s => if s ∈ members then (installed, slot) else (none, revoke slot s)
  | none => (installed, slot)

/-- One `refresh_source_view` turn that applies the verified prefix whose
tip has `members`; `caughtUp` is `update != CatchingUp`. -/
def refresh (members : List Source) (caughtUp : Bool) (installed : Option Source) (slot : Slot) :
    Option Source × Slot :=
  match recovered installed slot with
  | some s =>
    if caughtUp = true ∧ s ∈ members then
      ((fence members installed slot (some s)).1, observe (fence members installed slot (some s)).2 s)
    else fence members installed slot (some s)
  | none => fence members installed slot none

theorem refresh_recovered (members : List Source) (caughtUp : Bool) (disk : Option Source)
    (s : Source) (perm : Permission) :
    refresh members caughtUp none ⟨disk, some ⟨s, perm⟩⟩ =
      if caughtUp = true ∧ s ∈ members then
        ((if s ∈ members then (none, ⟨disk, some ⟨s, perm⟩⟩) else (none, revoke ⟨disk, some ⟨s, perm⟩⟩ s)).1,
          observe (if s ∈ members then (none, ⟨disk, some ⟨s, perm⟩⟩)
            else (none, revoke ⟨disk, some ⟨s, perm⟩⟩ s)).2 s)
      else if s ∈ members then (none, ⟨disk, some ⟨s, perm⟩⟩) else (none, revoke ⟨disk, some ⟨s, perm⟩⟩ s) :=
  rfl

/-- A recovered incarnation absent from the verified prefix is revoked
before the prefix is applied, whether or not the follower has caught up. -/
theorem refresh_revokes_absent_recovered {members : List Source} {caughtUp : Bool}
    {disk : Option Source} {s : Source} {perm : Permission} (absent : s ∉ members)
    (live : perm ≠ .failed) :
    refresh members caughtUp none ⟨disk, some ⟨s, perm⟩⟩ = (none, ⟨disk, some ⟨s, .revoked⟩⟩) := by
  have notBoth : ¬ (caughtUp = true ∧ s ∈ members) := fun h => absent h.2
  rewrite [refresh_recovered, if_neg notBoth, if_neg absent, revoke_some,
    if_pos (show s = s ∧ perm ≠ .failed from ⟨rfl, live⟩)]
  rfl

/-- A recovered incarnation still in the current view is only recorded as a
member: it is `Observed`, with no numbering authority. -/
theorem refresh_observes_recovered_member {members : List Source} {disk : Option Source} {s : Source}
    (present : s ∈ members) :
    refresh members true none ⟨disk, some ⟨s, .recovered⟩⟩ = (none, ⟨disk, some ⟨s, .observed⟩⟩) := by
  rewrite [refresh_recovered, if_pos (show true = true ∧ s ∈ members from ⟨rfl, present⟩),
    if_pos present]
  show ((none : Option Source), observe ⟨disk, some ⟨s, .recovered⟩⟩ s) =
    ((none : Option Source), ⟨disk, some ⟨s, .observed⟩⟩)
  rewrite [observe_recovered, if_pos (rfl : s = s)]
  rfl

/-- While catching up, a recovered member stays `Recovered`: the follower
grants nothing until it reaches the current view. -/
theorem catching_up_keeps_recovered {members : List Source} {disk : Option Source} {s : Source}
    (present : s ∈ members) :
    refresh members false none ⟨disk, some ⟨s, .recovered⟩⟩ = (none, ⟨disk, some ⟨s, .recovered⟩⟩) := by
  have notCaught : ¬ (false = true ∧ s ∈ members) := fun h => Bool.false_ne_true h.1
  rewrite [refresh_recovered, if_neg notCaught, if_pos present]
  rfl

theorem observed_has_no_authority {disk : Option Source} {s : Source} :
    authority (⟨disk, some ⟨s, .observed⟩⟩ : Slot).state = none := rfl

theorem revoked_has_no_authority {disk : Option Source} {s : Source} :
    authority (⟨disk, some ⟨s, .revoked⟩⟩ : Slot).state = none := rfl

/-! ## Mutation controls -/

section Controls

def mine : Source := (1, 5)
def lease0 : Lease := ⟨mine, 9, 3, true⟩
def bound : Record := ⟨77, 1, 9, 5⟩

/-- Omit the durable record: activate without publishing it. -/
def activateUnrecorded (slot : Slot) (l : Lease) : Bool × Slot :=
  (true, ⟨slot.disk, some ⟨l.member, .active l⟩⟩)

/-- Restore active numbering authority on reopen. -/
def reopenActive (disk : Option Source) (l : Lease) : Slot :=
  ⟨disk, disk.map (fun s => ⟨s, .active l⟩)⟩

/-- Skip the recovered incarnation in the observer: fence the installed one only. -/
def refreshInstalledOnly (members : List Source) (installed : Option Source) (slot : Slot) :
    Option Source × Slot :=
  fence members installed slot none

/-- Activate a recovered member on observation, before any renewal. -/
def observeActive (slot : Slot) (l : Lease) : Slot :=
  match slot.state with
  | some ⟨src, .recovered⟩ => if src = l.member then ⟨slot.disk, some ⟨src, .active l⟩⟩ else slot
  | _ => slot

/-- Accept a record without checking its scope binding or generation. -/
def decodeUnbound (keeper : Nat) : Option Record → Option (Option Source)
  | none => some none
  | some r => some (some (keeper, r.incarnation))

/-- Accept a lease for another WAL generation. -/
def storeInstallAnyGeneration (keeper : Nat) (persistOk : Bool) (slot : Slot) (l : Lease) : Bool × Slot :=
  if l.member.1 ≠ keeper then (false, slot) else install persistOk slot l

theorem control_reopen_fence :
    -- omitting the record leaves authority that a crash forgets
    (authority (activateUnrecorded ⟨none, none⟩ lease0).2.state = some mine ∧
      (activateUnrecorded ⟨none, none⟩ lease0).2.disk = none) ∧
    -- an active reopen numbers before following the directory
    (authority (reopenActive (some mine) lease0).state = some mine ∧
      authority (reopen (some mine)).state = none) ∧
    -- skipping the recovered incarnation leaves a removed identity unrevoked
    ((refreshInstalledOnly [] none ⟨some mine, some ⟨mine, .recovered⟩⟩).2.state = some ⟨mine, .recovered⟩ ∧
      (refresh [] true none ⟨some mine, some ⟨mine, .recovered⟩⟩).2.state = some ⟨mine, .revoked⟩) ∧
    -- activating on observation grants authority without a renewal
    (authority (observeActive ⟨some mine, some ⟨mine, .recovered⟩⟩ lease0).state = some mine ∧
      authority (refresh [mine] true none ⟨some mine, some ⟨mine, .recovered⟩⟩).2.state = none) ∧
    -- another scope or generation is accepted
    (decodeUnbound 1 (some ⟨78, 1, 9, 5⟩) = some (some mine) ∧ decode 77 1 9 (some ⟨78, 1, 9, 5⟩) = none ∧
      decodeUnbound 1 (some ⟨77, 1, 8, 5⟩) = some (some mine) ∧ decode 77 1 9 (some ⟨77, 1, 8, 5⟩) = none ∧
      decode 77 1 9 (some bound) = some (some mine)) ∧
    ((storeInstallAnyGeneration 1 true ⟨none, none⟩ ⟨mine, 8, 3, true⟩).1 = true ∧
      (storeInstall 1 9 true ⟨none, none⟩ ⟨mine, 8, 3, true⟩).1 = false) := by
  decide

end Controls

end Logkeeper.Feed.ReopenFence
