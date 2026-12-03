import Std

namespace Logkeeper.Contract

abbrev Epoch := Nat
abbrev Lsn := Nat
abbrev Bytes := List UInt8
abbrev StreamId := Nat
abbrev Record := Epoch × Bytes

inductive Tenure where
  | writer
  | custody
  deriving Repr, DecidableEq, BEq, Hashable

/-- Proposals distinguish handles even when the transport identity is shared. -/
structure Holder where
  proposal : Nat
  tenure : Tenure := .writer
  deriving Repr, DecidableEq, BEq, Hashable

structure Session where
  holder : Holder
  authorized : Bool
  deriving Repr, DecidableEq, BEq, Hashable

def Session.mayWrite (session : Session) : Bool :=
  session.authorized && decide (session.holder.tenure = .writer)

structure Limits where
  maxRecord : Nat
  maxBatchBytes : Nat
  quota : Nat
  deriving Repr, DecidableEq, BEq, Hashable

def maxBatchRecords : Nat := 4096

/-- The maximum wire LSN is reserved because the floor may be one past the head. -/
def maxLsn : Lsn := 2 ^ 64 - 1

structure Live where
  log : List Record := []
  floor : Lsn := 1
  sealed : Option (Epoch × Holder) := none
  ended : Option Lsn := none
  deriving Repr, DecidableEq, BEq, Hashable

inductive Stream where
  | absent
  | live (state : Live)
  deriving Repr, DecidableEq, BEq, Hashable

def Live.head (s : Live) : Lsn := s.log.length

def Stream.log : Stream → List Record
  | .absent => []
  | .live s => s.log

def Stream.head (s : Stream) : Lsn := s.log.length

def Stream.floor : Stream → Lsn
  | .absent => 1
  | .live s => s.floor

def Stream.sealed : Stream → Option (Epoch × Holder)
  | .absent => none
  | .live s => s.sealed

def Stream.ended : Stream → Option Lsn
  | .absent => none
  | .live s => s.ended

/-- The keeper enforces quiet admission. The safety contract has no clock premise. -/
inductive Guard where
  | none
  | quiet (ms : Nat)
  deriving Repr, DecidableEq, BEq, Hashable

inductive Mut where
  /-- The shell hashes the genesis before dispatch. One stream has one such address. -/
  | create (address : StreamId)
  | seal (epoch : Epoch) (guard : Guard)
  | append (epoch : Epoch) (position : Lsn) (records : List Bytes)
  | trim (epoch : Epoch) (through : Lsn)
  | endStream (epoch : Epoch) (size : Lsn)
  deriving Repr, DecidableEq, BEq, Hashable

def Mut.epoch : Mut → Option Epoch
  | .create _ => none
  | .seal e _ | .append e _ _ | .trim e _ | .endStream e _ => some e

inductive Mode where
  | linearizable
  | acknowledged
  deriving Repr, DecidableEq, BEq, Hashable

inductive Obs where
  | head (mode : Mode)
  | read (start : Lsn) (max : Nat)
  deriving Repr, DecidableEq, BEq, Hashable

structure View where
  head : Lsn
  floor : Lsn
  epoch : Option Epoch
  tenure : Option Tenure
  mine : Bool
  ended : Bool
  retainedBytes : Option Nat
  deriving Repr, DecidableEq, BEq, Hashable

structure Page where
  head : Lsn
  floor : Lsn
  ended : Bool
  records : List (Lsn × Bytes)
  deriving Repr, DecidableEq, BEq, Hashable

inductive Value where
  | unit
  | stream (id : StreamId)
  | position (lsn : Lsn)
  | view (view : View)
  | page (page : Page)
  deriving Repr, DecidableEq, BEq, Hashable

inductive Error where
  | fenced (current : Epoch) (tenure : Tenure)
  | active (quietMs : Nat)
  | conflict (head : Lsn)
  | trimmed (floor : Lsn)
  | tooLarge (max : Nat)
  | full
  | unauthorized
  | notFound
  | ended (size : Lsn)
  | unavailable
  | corrupted
  deriving Repr, DecidableEq, BEq, Hashable

inductive Response where
  | ok (value : Value)
  | err (error : Error)
  deriving Repr, DecidableEq, BEq, Hashable

def Response.unknown : Response → Bool
  | .err .unavailable | .err .corrupted => true
  | _ => false

/-- Refusal predicates with payloads constrained elsewhere. -/
inductive Refusal where
  | exact (error : Error)
  | emptyBatch
  | positionOverflow
  | fenced
  deriving Repr, DecidableEq

def Refusal.matches (head : Lsn) (error : Error) : Refusal → Bool
  | .exact expected => decide (expected = error)
  | .emptyBatch => match error with | .conflict _ => true | _ => false
  | .positionOverflow => decide (error = .conflict head)
  | .fenced => match error with | .fenced .. => true | _ => false

structure Decision where
  refusals : List Refusal
  success : Option (Value × Stream)
  deriving Repr, DecidableEq

end Logkeeper.Contract
