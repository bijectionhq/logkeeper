import Logkeeper.Contract.Types

namespace Logkeeper.Contract.Spec

namespace Scalar

/-- Scalar views used by the Verus links. Authorization and wire-to-contract conversions
    are supplied by the caller of these factors. -/
inductive SealDecision where
  | install | same | fenced
  deriving DecidableEq

structure ArgDecision where
  empty : Bool
  count : Bool
  record : Bool
  batch : Bool
  deriving DecidableEq

structure PutRefusals where
  fenced : Bool
  ended : Bool
  trimmed : Bool
  conflict : Bool
  full : Bool
  deriving DecidableEq

inductive TrimDecision where
  | fenced
  | conflict
  | advance (floor : Lsn)
  deriving DecidableEq

inductive EndDecision where
  | fenced
  | ended (size : Lsn)
  | conflict
  | install
  | same
  deriving DecidableEq

inductive CreateDecision where
  | unauthorized
  | ended (size : Lsn)
  | install
  | same
  deriving DecidableEq

def holds (sealed : Option (Epoch × Nat)) (epoch : Epoch) (proposal : Nat) : Bool :=
  decide (sealed = some (epoch, proposal))

def sealRefuses (current epoch : Epoch) (sameHolder : Bool) : Bool :=
  decide (epoch < current ∨ (epoch = current ∧ sameHolder = false))

def decideSeal (sealed : Option (Epoch × Nat)) (epoch : Epoch) (proposal : Nat) : SealDecision :=
  match sealed with
  | none => .install
  | some (current, holder) =>
    if sealRefuses current epoch (holder == proposal) then .fenced
    else if current == epoch then .same else .install

def argOk (count : Nat) (anyRecordTooLarge : Bool) (total maxBatchBytes : Nat) : ArgDecision :=
  ⟨decide (count = 0), decide (maxBatchRecords < count), anyRecordTooLarge,
    decide (1 < count ∧ maxBatchBytes < total)⟩

def putGap (head position : Lsn) : Bool :=
  decide (head + 1 < position ∨ position = 0)

def extendsAt (head position : Lsn) : Bool := decide (position = head + 1)

def belowFloor (position floor : Lsn) : Bool := Nat.blt position floor

def decidePut (held ended : Bool) (position floor head : Lsn) (identical room : Bool) : PutRefusals :=
  let extending := extendsAt head position
  ⟨!held, ended && extending, belowFloor position floor,
    putGap head position || (Nat.ble position head && !identical), extending && !room⟩

def trimPastHead (through head : Lsn) : Bool := Nat.blt head through

def floorAfterTrim (floor through : Lsn) : Lsn := max floor (through + 1)

def decideTrim (held : Bool) (through floor head : Lsn) : TrimDecision :=
  if !held then .fenced
  else if trimPastHead through head then .conflict
  else if floor ≤ through ∧ maxLsn ≤ through then .conflict
  else .advance (floorAfterTrim floor through)

def equalSize (expected actual : Lsn) : Bool := expected == actual

def decideEnd (held : Bool) (ended : Option Lsn) (size head : Lsn) : EndDecision :=
  if !held then .fenced
  else match ended with
  | some z => if equalSize z size then .same else .ended z
  | none => if equalSize head size then .install else .conflict

def decideCreate (mayWrite created : Bool) (ended : Option Lsn) : CreateDecision :=
  if !mayWrite then .unauthorized
  else match ended with
  | some z => .ended z
  | none => if created then .same else .install

end Scalar

def retained (log : List Record) (floor head : Lsn) : Nat :=
  ((log.take head).drop (floor - 1)).foldl (fun size r => size + r.2.length) 0

def holds (sealed : Option (Epoch × Holder)) (session : Session) (epoch : Epoch) : Bool :=
  Scalar.holds (sealed.map fun (e, holder) => (e, if holder = session.holder then 1 else 0)) epoch 1 &&
    decide (session.holder.tenure = .writer)

def decideCreate (session : Session) (ended : Option Lsn) : Bool :=
  session.mayWrite && ended.isNone

def decideSeal (sealed : Option (Epoch × Holder)) (session : Session) (epoch : Epoch) : Bool :=
  session.authorized && match sealed with
  | none => true
  | some (current, holder) => decide (current < epoch ∨ (current = epoch ∧ holder = session.holder))

def decideTrim (s : Live) (session : Session) (epoch : Epoch) (through : Lsn) : Bool :=
  session.mayWrite && holds s.sealed session epoch && decide (through ≤ s.head)

def decideEnd (s : Live) (session : Session) (epoch : Epoch) (size : Lsn) : Bool :=
  session.mayWrite && holds s.sealed session epoch &&
    decide (size = s.head ∧ (s.ended = none ∨ s.ended = some size))

def forbid (condition : Bool) (refusal : Refusal) : List Refusal :=
  if condition then [refusal] else []

def rejectWhen (condition : Bool) (error : Error) : List Refusal :=
  forbid condition (.exact error)

def argRefusals (limits : Limits) (position : Lsn) (records : List Bytes) : List Refusal :=
  let flags := Scalar.argOk records.length
    (records.any (fun r => decide (limits.maxRecord < r.length)))
    (records.map List.length).sum limits.maxBatchBytes
  forbid flags.empty .emptyBatch ++
  rejectWhen flags.count (.tooLarge maxBatchRecords) ++
  rejectWhen flags.record (.tooLarge limits.maxRecord) ++
  rejectWhen flags.batch (.tooLarge limits.maxBatchBytes) ++
  forbid (decide (maxLsn ≤ position + records.length - 1)) .positionOverflow

def argOk (limits : Limits) (position : Lsn) (records : List Bytes) : Bool :=
  (argRefusals limits position records).isEmpty

def decideWith (refusals : List Refusal) (value : Value) (next : Stream) : Decision :=
  ⟨refusals, if refusals.isEmpty then some (value, next) else none⟩

def absentRefusals (allowed : Bool) : List Refusal :=
  .exact .notFound :: rejectWhen (!allowed) .unauthorized

def writerRefusals (s : Live) (session : Session) (epoch : Epoch) : List Refusal :=
  rejectWhen (!session.mayWrite) .unauthorized ++ forbid (!holds s.sealed session epoch) .fenced

def sealRefusals (s : Live) (session : Session) (epoch : Epoch) : List Refusal :=
  rejectWhen (!session.authorized) .unauthorized ++
  forbid (s.sealed.any fun (current, holder) =>
    Scalar.sealRefuses current epoch (decide (holder = session.holder))) .fenced

/-- A guarded Writer may report current activity while trying to install a
new epoch. An earlier uncommitted promise can supply the activity witness. -/
def permitsActive (stream : Stream) (session : Session) (op : Mut) (quietMs : Nat) : Bool :=
  match stream, op with
  | .live live, .seal epoch (.quiet requested) =>
    session.mayWrite && 0 < requested && quietMs == requested &&
      live.sealed.all (fun current => current.1 < epoch)
  | _, _ => false

def addRecord (s : Live) (r : Record) : Live :=
  { s with log := s.log ++ [r] }

/-- Evaluate the content checks for a single record, independently of authorization and the floor. -/
def recordRefusals (limits : Limits) (s : Live) (position : Lsn) (r : Record) : List Refusal :=
  rejectWhen (Scalar.putGap s.head position) (.conflict s.head) ++
    match s.log[position - 1]? with
    | some old => rejectWhen (decide (old ≠ r)) (.conflict s.head)
    | none =>
      if position = s.head + 1 then
        (s.ended.toList.map (fun size => .exact (.ended size))) ++
        rejectWhen (decide (limits.quota < retained s.log s.floor s.head + r.2.length)) .full
      else []

def decidePut (limits : Limits) (s : Live) (session : Session) (epoch : Epoch)
    (position : Lsn) (bytes : Bytes) : Decision :=
  decideWith (writerRefusals s session epoch ++ rejectWhen (Scalar.belowFloor position s.floor) (.trimmed s.floor) ++
    recordRefusals limits s position (epoch, bytes)) (.position position)
    (.live (if position = s.head + 1 then addRecord s (epoch, bytes) else s))

def put (limits : Limits) (s : Stream) (session : Session) (epoch : Epoch)
    (position : Lsn) (bytes : Bytes) : Decision :=
  match s with
  | .absent => ⟨absentRefusals session.mayWrite, none⟩
  | .live s => decidePut limits s session epoch position bytes

/-- Check each record in order and retain the result of the longest admitted prefix. -/
def scan (limits : Limits) (session : Session) (epoch : Epoch)
    (position : Lsn) (s : Stream) (records : List Bytes) : List Stream × List Refusal :=
  match records with
  | [] => ([s], [])
  | bytes :: rest =>
    let d := put limits s session epoch position bytes
    match d.success with
    | none => ([s], d.refusals)
    | some (_, next) =>
      let (states, refusals) := scan limits session epoch (position + 1) next rest
      (s :: states, refusals)

/-- A batch refusal reports the original head. A successful prefix only adds at its tail, so
    the first conflict, if any, precedes every addition. -/
def originalRefusal (s : Stream) : Refusal → Refusal
  | .exact (.conflict _) => .exact (.conflict s.head)
  | refusal => refusal

/-- State reasons may coexist. In particular a batch can be both too large and trimmed,
    or both fenced and divergent. Compute the content reasons independently of the holder
    and floor guards that control which prefixes can actually take effect. -/
def appendStateRefusals (limits : Limits) (s : Live) (position : Lsn) (epoch : Epoch)
    (records : List Bytes) : List Refusal :=
  let first := position - 1
  let overlap := (s.log.drop first).take records.length
  let added := records.drop overlap.length
  rejectWhen (decide (s.head + 1 < position ∨ position = 0 ∨ overlap ≠ (records.take overlap.length).map (epoch, ·)))
    (.conflict s.head) ++
  (if added.isEmpty then [] else s.ended.toList.map (fun size => .exact (.ended size))) ++
  rejectWhen (decide (s.head + 1 ≥ position ∧ position ≠ 0 ∧ added ≠ [] ∧
    limits.quota < retained s.log s.floor s.head + (added.map List.length).sum)) .full

def appendRefusals (limits : Limits) (s : Stream) (session : Session) (epoch : Epoch)
    (position : Lsn) (records : List Bytes) : List Refusal :=
  match s with
  | .absent => absentRefusals session.mayWrite
  | .live s =>
    writerRefusals s session epoch ++ rejectWhen (Scalar.belowFloor position s.floor) (.trimmed s.floor) ++
    appendStateRefusals limits s position epoch records

def decideAppend (limits : Limits) (s : Stream) (session : Session) (epoch : Epoch)
    (position : Lsn) (records : List Bytes) : Decision :=
  let (states, stopped) := scan limits session epoch position s records
  let stateReasons :=
    if records.isEmpty || !stopped.isEmpty then
      appendRefusals limits s session epoch position records ++ stopped.map (originalRefusal s)
    else []
  decideWith (argRefusals limits position records ++ stateReasons)
    (.position (position + records.length - 1)) (states.getLast?.getD s)

def createState : Stream → Stream
  | .absent => .live {}
  | .live l => .live l

def decide (limits : Limits) (s : Stream) (session : Session) : Mut → Decision
  | .create id =>
    let closed := Scalar.decideCreate true false s.ended
    let ended := match closed with | .ended size => [.exact (.ended size)] | _ => []
    decideWith (rejectWhen (!session.mayWrite) .unauthorized ++ ended) (.stream id)
      (createState s)
  | .append epoch position records => decideAppend limits s session epoch position records
  | .seal epoch _ =>
    match s with
    | .absent => ⟨absentRefusals session.authorized, none⟩
    | .live live =>
      decideWith (sealRefusals live session epoch) (.position live.head)
        (.live { live with sealed := some (epoch, session.holder) })
  | .trim epoch through =>
    match s with
    | .absent => ⟨absentRefusals session.mayWrite, none⟩
    | .live live =>
      decideWith (writerRefusals live session epoch ++
        rejectWhen (Scalar.trimPastHead through live.head) (.conflict live.head)) .unit
        (.live { live with floor := Scalar.floorAfterTrim live.floor through })
  | .endStream epoch size =>
    match s with
    | .absent => ⟨absentRefusals session.mayWrite, none⟩
    | .live live =>
      let mismatch := match live.ended with
        | some z => rejectWhen (!(Scalar.equalSize z size)) (.ended z) ++
          rejectWhen (Scalar.equalSize z size && !(Scalar.equalSize live.head size)) (.conflict live.head)
        | none => rejectWhen (!(Scalar.equalSize live.head size)) (.conflict live.head)
      decideWith (writerRefusals live session epoch ++ mismatch) .unit
        (.live { live with ended := some size })

def effects (limits : Limits) (s : Stream) (session : Session) (m : Mut) : List Stream :=
  match m with
  | .append epoch position records =>
    if argOk limits position records then (scan limits session epoch position s records).1 else [s]
  | _ => s :: ((decide limits s session m).success.map Prod.snd).toList

def view (s : Live) (session : Session) : View :=
  let mine := s.sealed.any (fun (_, holder) => Decidable.decide (holder = session.holder)) && session.authorized
  ⟨s.head, s.floor, s.sealed.map Prod.fst, s.sealed.map (fun (_, h) => h.tenure),
    mine, s.ended.isSome, some (retained s.log s.floor s.head)⟩

def epochLE : Option Epoch → Option Epoch → Bool
  | none, _ => true
  | some _, none => false
  | some e, some e' => Nat.ble e e'

def shadowBounds (s : Live) (head floor : Lsn) (ended : Bool) : Bool :=
  Nat.ble head s.head && Nat.ble 1 floor && Nat.ble floor (min s.floor (head + 1)) &&
    (!ended || s.ended == some head)

def pageRecords (log : List Record) (head start : Lsn) (max : Nat) : List (Lsn × Bytes) :=
  if start = 0 then [] else
    (((log.take head).drop (start - 1)).take max).zipIdx start |>.map
      (fun (record, lsn) => (lsn, record.2))

/-- The applied U6(d) requires exact retained bytes for the holding session.
    The same field in a reader's view is advisory. -/
def permits (s : Stream) (seals : List (Epoch × Holder)) (session : Session) :
    Obs → Response → Bool
  | _, .err .unavailable | _, .err .corrupted => true
  | _, .err .notFound => s == .absent
  | .read start _, .err (.trimmed floor) =>
    match s with
    | .absent => false
    | .live l => Nat.blt start floor && Nat.ble floor l.floor
  | .read start max, .ok (.page p) =>
    match s with
    | .absent => false
    | .live l => shadowBounds l p.head p.floor p.ended &&
        Nat.ble p.floor start && Decidable.decide (p.records = pageRecords l.log p.head start max)
  | .head .linearizable, .ok (.view v) =>
    match s with
    | .absent => false
    | .live l =>
      let exact := view l session
      Decidable.decide (v = { exact with retainedBytes := if exact.mine then exact.retainedBytes else v.retainedBytes })
  | .head .acknowledged, .ok (.view v) =>
    match s with
    | .absent => false
    | .live l => shadowBounds l v.head v.floor v.ended &&
        epochLE v.epoch (l.sealed.map Prod.fst) && !v.mine &&
        (match v.epoch, v.tenure with
         | none, none => true
         | some e, some t => seals.any (fun (epoch, holder) => Decidable.decide (epoch = e ∧ holder.tenure = t))
         | _, _ => false) &&
        (!(view l session).mine || v.retainedBytes == some (retained l.log v.floor v.head))
  | _, _ => false

end Logkeeper.Contract.Spec
