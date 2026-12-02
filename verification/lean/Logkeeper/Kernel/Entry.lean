import Std

namespace Logkeeper.Kernel

set_option warningAsError true

abbrev KeeperId := Nat
abbrev HistoryKey := Nat
abbrev Zone := Nat
abbrev IdentityId := Fin (2 ^ 256)
abbrev Lsn := Nat

inductive Tenure where
  | writer
  | custody
  deriving DecidableEq, Repr

structure Ballot where
  epoch : Nat
  identity : IdentityId
  proposal : Nat
  tenure : Tenure
  deriving DecidableEq, Repr

structure Params where
  n : Nat
  quietMs : Nat
  quotaBytes : Nat
  maxRecordBytes : Nat
  maxBatchBytes : Nat
  deriving DecidableEq, Repr

def Params.f (params : Params) : Nat := params.n / 2

structure Member where
  keeper : KeeperId
  key : HistoryKey
  deriving DecidableEq, Repr

abbrev Ensemble := List (Member × Zone)

structure Genesis where
  journal : Nat
  creator : IdentityId
  nonce : Nat
  rosterAt : Nat
  params : Params
  members : Ensemble
  deriving DecidableEq, Repr

/-- Each constructor carries the common epoch and record-count header.
The chain index and previous digest are derived by the history layer. -/
inductive Link where
  | seal (epoch pos proposal : Nat) (tenure : Tenure)
  | reconfigure (epoch pos slot : Nat) (member : Member) (zone : Zone) (rosterAt : Nat)
  | end_ (epoch pos : Nat)
  deriving DecidableEq, Repr

def Link.epoch : Link → Nat
  | .seal epoch _ _ _ | .reconfigure epoch _ _ _ _ _ | .end_ epoch _ => epoch

def Link.at : Link → Nat
  | .seal _ pos _ _ | .reconfigure _ pos _ _ _ _ | .end_ _ pos => pos

def Link.isReconfigure : Link → Bool
  | .reconfigure .. => true
  | _ => false

def Link.isSeal (ballot : Ballot) : Link → Bool
  | .seal epoch _ proposal tenure =>
      decide (epoch = ballot.epoch ∧ proposal = ballot.proposal ∧ tenure = ballot.tenure)
  | _ => false

inductive Entry (Payload : Type) where
  | record (payload : Payload)
  | link (body : Link)
  deriving DecidableEq, Repr

variable {Payload : Type}

def Entry.record? : Entry Payload → Option Payload
  | .record payload => some payload
  | .link _ => none

def Entry.link? : Entry Payload → Option Link
  | .link body => some body
  | .record _ => none

def records (log : List (Entry Payload)) : List Payload := log.filterMap Entry.record?

def links (log : List (Entry Payload)) : List Link := log.filterMap Entry.link?

def endSize (chain : List Link) : Option Lsn :=
  chain.findSome? fun link => match link with
    | .end_ _ size => some size
    | _ => none

def members (ensemble : Ensemble) : List Member := ensemble.map Prod.fst

/-- Durable keeper images survive rotations of their history keys. -/
def keeperIds (ensemble : Ensemble) : List KeeperId := (members ensemble).map Member.keeper

def DomainOK (ensemble : Ensemble) (f : Nat) : Prop :=
  ensemble.all (fun (_, zone) => decide ((ensemble.countP (fun item => item.2 == zone)) ≤ f)) =
    true

instance (ensemble : Ensemble) (f : Nat) : Decidable (DomainOK ensemble f) :=
  inferInstanceAs (Decidable (_ = true))

def Distinct (ensemble : Ensemble) : Prop :=
  ((members ensemble).map Member.keeper).Nodup ∧ ((members ensemble).map Member.key).Nodup

instance (ensemble : Ensemble) : Decidable (Distinct ensemble) :=
  inferInstanceAs (Decidable (_ ∧ _))

def Genesis.WellFormed (g : Genesis) : Prop :=
  3 ≤ g.params.n ∧ g.params.n % 2 = 1 ∧ g.members.length = g.params.n ∧
    Distinct g.members ∧ DomainOK g.members g.params.f

def applyLink (ensemble : Ensemble) : Link → Ensemble
  | .reconfigure _ _ slot member zone _ => ensemble.set slot (member, zone)
  | _ => ensemble

def gov (g : Genesis) (log : List (Entry Payload)) (i : Nat) : Ensemble :=
  (links (log.take i)).foldl applyLink g.members

def voters (g : Genesis) (log : List (Entry Payload)) (i : Nat) : List Ensemble :=
  let before := gov g log i
  match log[i]? with
  | some (.link (.reconfigure ..)) => [before, gov g log (i + 1)]
  | _ => [before]

def chainEpoch (chain : List Link) : Option Nat := chain.getLast?.map Link.epoch

/-- Epoch of a record at a one-based LSN. A link at a record count precedes the next record. -/
def epochAt (ats epochs : List Nat) (atLsn : Lsn) : Option Nat :=
  ((ats.zip epochs).takeWhile (fun link => link.1 < atLsn)).getLast?.map Prod.snd

def epochAtEntry (log : List (Entry Payload)) (i : Nat) : Option Nat :=
  chainEpoch (links (log.take (i + 1)))

def cutOf (log : List (Entry Payload)) (i : Nat) : Nat × Nat :=
  let history := log.take i
  ((records history).length, (links history).length)

/-- Every link before the cut fits, including at the same record count.
The first link after the cut may also share that record count. -/
def CutOK (ats : List Nat) (size link : Nat) : Prop :=
  link ≤ ats.length ∧
    ((ats.take link).getLast?.all fun pos => pos ≤ size) = true ∧
    (ats[link]?.all fun pos => size ≤ pos) = true

instance (ats : List Nat) (size link : Nat) : Decidable (CutOK ats size link) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))

def ValidLink (g : Genesis) (chain : List Link) (size : Nat) (link : Link) : Prop :=
  let epoch := chainEpoch chain
  link.at = size ∧
  match link with
  | .seal e _ _ _ => (epoch.all fun prev => prev < e) = true
  | .reconfigure e _ slot member zone _ =>
      let before := chain.foldl applyLink g.members
      let after := applyLink before link
      epoch = some e ∧ slot < before.length ∧
        before[slot]? ≠ some (member, zone) ∧ Distinct after ∧ DomainOK after g.params.f
  | .end_ e _ => epoch = some e ∧ endSize chain = none

instance (g : Genesis) (chain : List Link) (size : Nat) (link : Link) :
    Decidable (ValidLink g chain size link) := by
  unfold ValidLink
  cases link <;> infer_instance

def ValidNext (g : Genesis) (history : List (Entry Payload)) (link : Link) : Prop :=
  ValidLink g (links history) (records history).length link

instance (g : Genesis) (history : List (Entry Payload)) (link : Link) :
    Decidable (ValidNext g history link) :=
  inferInstanceAs (Decidable (ValidLink g (links history) (records history).length link))

def validEntry (g : Genesis) (history : List (Entry Payload)) : Entry Payload → Bool
  | .record _ => (endSize (links history)).isNone
  | .link link => decide (ValidNext g history link)

def rank (synced : Option Ballot) (len : Nat) : Option Nat × Nat :=
  (synced.map Ballot.epoch, len)

/-- New ensembles in chain order after the supplied starting ensemble. -/
def changedEnsembles (current : Ensemble) : List Link → List Ensemble
  | [] => []
  | link :: rest =>
      let next := applyLink current link
      let later := changedEnsembles next rest
      if link.isReconfigure then next :: later else later

/-- Interpret the links first named beyond a known lower bound. The first ensemble
is the one governing the known chain. Each accepted chain then continues from it. -/
def namedEnsembles (g : Genesis) (known : List Link) (replies : List (List Link)) : List Ensemble :=
  let initial := known.foldl applyLink g.members
  initial :: replies.flatMap (changedEnsembles initial)

end Logkeeper.Kernel
