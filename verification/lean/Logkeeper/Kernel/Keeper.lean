import Logkeeper.Kernel.Entry

namespace Logkeeper.Kernel

set_option warningAsError true

structure Sigma (Payload : Type) where
  genesis : Genesis
  promised : Option Ballot := none
  synced : Option Ballot := none
  log : List (Entry Payload) := []
  cut : Nat := 0
  floor : Lsn := 1
  deriving DecidableEq, Repr

def Sigma.params {Payload : Type} (state : Sigma Payload) : Params := state.genesis.params

/-- The retained chain includes accepted links for locate. Only the committed
prefix can support an Ended reply. -/
structure DepartedChain where
  links : List Link
  committedLinks : Nat
  deriving DecidableEq, Repr

inductive Life (Payload : Type) where
  | absent
  | live (state : Sigma Payload)
  | departed (chain : DepartedChain)
  | gone
  deriving DecidableEq, Repr

inductive Role where
  | client
  | writer
  | repairer
  deriving DecidableEq, Repr

inductive JoinRole where
  | create
  | learn
  deriving DecidableEq, Repr

structure Ctx where
  identity : IdentityId
  «class» : Role
  keeper : KeeperId
  key : HistoryKey
  idleMs : Nat
  deriving DecidableEq, Repr

def Ctx.member (ctx : Ctx) : Member := ⟨ctx.keeper, ctx.key⟩

/-- Byte counts are taken from the payload representation, independently of hashing. -/
class PayloadSize (Payload : Type) where
  byteSize : Payload → Nat

instance : PayloadSize ByteArray := ⟨ByteArray.size⟩

inductive KRequest (Payload : Type) where
  | join (genesis : Genesis) (role : JoinRole)
  | promise (b : Ballot)
  | accept (b : Ballot) (start : Nat) (entries : List (Entry Payload)) (cut : Nat) (floor : Lsn)
  | fetch (b : Ballot) (fromIdx max : Nat)
  | trim (b : Ballot) (through : Nat)
  | observe (b : Option Ballot) (afterLink : Nat)
  | discard (b : Ballot)
  deriving DecidableEq, Repr

inductive KReply (Payload : Type) where
  | joined
  | promised (synced : Option Ballot) (len cut : Nat) (floor : Lsn)
  | accepted (len : Nat)
  | entries (fromIdx : Nat) (entries : List (Entry Payload))
  | trimmed (floor : Lsn)
  | observed (len cut : Nat) (floor : Lsn) (promised synced : Option Ballot) (ended : Bool)
      (retainedBytes idleMs : Nat) (links : List Link)
  | fenced (promised : Option Ballot)
  | active (quietMs : Nat)
  | unauthorized
  | notMember
  | departed
  | gone
  | conflict (cut : Nat)
  | invalidLink
  | ended (size : Nat)
  | busy
  deriving DecidableEq, Repr

def RoleAllows (role : Role) (tenure : Tenure) : Prop :=
  (role = .writer ∧ tenure = .writer) ∨ (role = .repairer ∧ tenure = .custody)

instance (role : Role) (tenure : Tenure) : Decidable (RoleAllows role tenure) :=
  inferInstanceAs (Decidable (_ ∨ _))

def Authorized (ctx : Ctx) (b : Ballot) : Prop :=
  b.identity = ctx.identity ∧ RoleAllows ctx.class b.tenure

instance (ctx : Ctx) (b : Ballot) : Decidable (Authorized ctx b) :=
  inferInstanceAs (Decidable (_ ∧ _))

def FenceAdmits (promised : Option Ballot) (b : Ballot) : Prop :=
  promised = none ∨ (promised.any fun prev => prev.epoch < b.epoch) = true ∨ promised = some b

instance (promised : Option Ballot) (b : Ballot) : Decidable (FenceAdmits promised b) :=
  inferInstanceAs (Decidable (_ ∨ _ ∨ _))

def GuardAdmits (promised : Option Ballot) (b : Ballot) (idleMs quietMs : Nat) : Prop :=
  promised = none ∨ promised = some b ∨ b.tenure = .writer ∨ quietMs ≤ idleMs

instance (promised : Option Ballot) (b : Ballot) (idleMs quietMs : Nat) :
    Decidable (GuardAdmits promised b idleMs quietMs) :=
  inferInstanceAs (Decidable (_ ∨ _ ∨ _ ∨ _))

namespace Keeper

abbrev Result (Payload : Type) := Life Payload × KReply Payload × Bool

end Keeper
end Logkeeper.Kernel
