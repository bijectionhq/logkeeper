import Logkeeper.Feed.Continuity

namespace Logkeeper.Feed.BirthKey

open Logkeeper.Ideal

inductive Head (W : Type) where
  | cold (through : Nat)
  | hot (genesis : Genesis W)
  | ended (through : Nat)

structure HeadRecord (W : Type) where
  db : Database
  version : Nat
  feedKey : Nat
  value : Head W

def birth (db : Database) (version key through : Nat) : HeadRecord W :=
  ⟨db, version, key, .cold through⟩

/-- `Log::prepare` copies the current head's key while making a fresh segment. -/
def prepare (current : HeadRecord W) (base : Nat) (writer : W) (members : List Nat) : Genesis W :=
  ⟨current.db, current.feedKey, base, writer, members⟩

inductive SealEffect (W : Type) where
  | park (through : Nat)
  | install (base : Nat) (writer : W) (members : List Nat)
  | endAt (through : Nat)

def candidate (current : HeadRecord W) (effect : SealEffect W) : HeadRecord W :=
  { current with version := current.version + 1, value := match effect with
      | .park through => .cold through
      | .install base writer members => .hot (prepare current base writer members)
      | .endAt through => .ended through }

/-- The successful CAS path, after the transition has done any fence work.
Adoption is create-only. A later wake, park, roll, or ending is a seal CAS. -/
inductive FromBirth (db : Database) (key : Nat) : HeadRecord W → Prop
  | born (version through : Nat) : FromBirth db key (birth db version key through)
  | sealed {prev : HeadRecord W} (history : FromBirth db key prev) (effect : SealEffect W) :
      FromBirth db key (candidate prev effect)

theorem head_cas_keeps_birth_key {db : Database} {key : Nat} {s : HeadRecord W}
    (history : FromBirth db key s) : s.feedKey = key ∧ s.db = db := by
  induction history with
  | born _ _ => exact ⟨rfl, rfl⟩
  | sealed _ _ ih => exact ih

theorem installed_genesis_keeps_birth_key {db : Database} {key : Nat} {s : HeadRecord W}
    (history : FromBirth db key s) {g : Genesis W} (installed : s.value = .hot g) :
    g.feedKey = key ∧ g.db = db := by
  cases history with
  | born _ _ => cases installed
  | @sealed prev h effect =>
    cases effect with
    | park _ => cases installed
    | endAt _ => cases installed
    | install base writer members =>
      change Head.hot (prepare prev base writer members) = .hot g at installed
      cases installed
      exact head_cas_keeps_birth_key h

/-- A compare failure does not install this attempt's candidate. `live` is
the record at the register when the compare fails, possibly written by a winner. -/
def compareResult (matched : Bool) (live proposed : HeadRecord W) : HeadRecord W :=
  if matched then proposed else live

def lostReplyHead (observed : HeadRecord W) (reread : Option (HeadRecord W)) : HeadRecord W :=
  reread.getD observed

theorem lost_seal_preserves_live_head (observed live : HeadRecord W) (effect : SealEffect W) :
    compareResult false live (candidate observed effect) = live ∧
    lostReplyHead observed none = observed := ⟨rfl, rfl⟩

theorem lost_reply_uses_successful_reread (observed winner : HeadRecord W) :
    lostReplyHead observed (some winner) = winner := rfl

/-- Symbolic canonical `SegmentHeader::put` payload, including the feed key.
The remaining header fields may be retained by the abstract encoding. -/
def keyPayload (g : Genesis W) : Database × Nat × Nat × W × List Nat :=
  (g.db, g.feedKey, g.base, g.writerKey, g.members)

theorem signed_segment_binds_feed_key {D W : Type}
    (hash : Database × Nat × Nat × W × List Nat → Nat)
    (collisionFree : ∀ a b, hash a = hash b → a = b) («seal» : BatchSeal D)
    {a b : Genesis W}
    (signature : «seal».signedPayload a.writerKey (hash (keyPayload a)) =
      «seal».signedPayload b.writerKey (hash (keyPayload b))) : a.feedKey = b.feedKey := by
  have hit : hash (keyPayload a) = hash (keyPayload b) :=
    congrArg (fun token : W × (String × (Nat × BatchSeal D)) => token.2.2.1) signature
  exact congrArg (fun fields : Database × Nat × Nat × W × List Nat => fields.2.1)
    (collisionFree _ _ hit)

/-- Removing the feed key makes the two signed headers identical in this example. -/
theorem omitting_key_from_header_control (g : Genesis W) :
    let other := { g with feedKey := g.feedKey + 1 }
    (g.db, g.base, g.writerKey, g.members) = (other.db, other.base, other.writerKey, other.members) ∧
      g.feedKey ≠ other.feedKey := by
  refine ⟨rfl, ?_⟩
  change g.feedKey ≠ g.feedKey + 1
  omega

theorem rederiving_key_on_wake_control (db : Database) (writer : W) :
    let current : HeadRecord W := birth db 0 (db.id + 1) 0
    let next := { prepare current 1 writer [] with feedKey := db.id }
    next.feedKey ≠ current.feedKey := by
  change db.id ≠ db.id + 1
  omega

end Logkeeper.Feed.BirthKey
