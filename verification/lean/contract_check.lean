import Lean
import Logkeeper.Contract.Check

open Lean Logkeeper.Contract

private def field (json : Json) (name : String) : Except String Json :=
  (json.getObjVal? name).mapError fun err => s!"{name}: {err}"

private def nat (json : Json) (name : String) : Except String Nat :=
  (field json name >>= Json.getNat?).mapError fun err => s!"{name}: {err}"

private def boolField (json : Json) (name : String) : Except String Bool :=
  (field json name >>= Json.getBool?).mapError fun err => s!"{name}: {err}"

private def tag (json : Json) (name : String) : Except String String :=
  field json name >>= Json.getStr?

private def nullable (parse : Json → Except String α) : Json → Except String (Option α)
  | .null => .ok none
  | json => some <$> parse json

private def items (parse : Json → Except String α) (json : Json) : Except String (List α) := do
  (← json.getArr?).toList.mapM parse

private def byte (json : Json) : Except String UInt8 := do
  let value ← json.getNat?
  if value < 256 then return UInt8.ofNat value
  else throw s!"byte out of range: {value}"

private def tenure (json : Json) : Except String Tenure := do
  match ← json.getStr? with
  | "writer" => return .writer
  | "custody" => return .custody
  | t => throw s!"unknown tenure: {t}"

private def mode (json : Json) : Except String Mode := do
  match ← json.getStr? with
  | "linearizable" => return .linearizable
  | "acknowledged" => return .acknowledged
  | m => throw s!"unknown head mode: {m}"

private def limits (json : Json) : Except String Limits :=
  return ⟨← nat json "max_record", ← nat json "max_batch_bytes", ← nat json "quota"⟩

private def session (json : Json) : Except String Session :=
  return ⟨⟨← nat json "proposal", ← field json "tenure" >>= tenure⟩, ← boolField json "authorized"⟩

private def guardField (json : Json) : Except String Guard := do
  match json.getObjVal? "guard" with
  | .error _ | .ok .null => return .none
  | .ok spec =>
    match ← tag spec "kind" with
    | "none" => return .none
    | "quiet" => return .quiet (← nat spec "ms")
    | kind => throw s!"unknown seal guard: {kind}"

private def op (json : Json) : Except String Op := do
  match ← tag json "kind" with
  | "create" => return .mut (.create (← nat json "stream"))
  | "seal" => return .mut (.seal (← nat json "epoch") (← guardField json))
  | "append" =>
    return .mut (.append (← nat json "epoch") (← nat json "at")
      (← field json "records" >>= items (items byte)))
  | "trim" => return .mut (.trim (← nat json "epoch") (← nat json "through"))
  | "end" => return .mut (.endStream (← nat json "epoch") (← nat json "size"))
  | "head" => return .obs (.head (← field json "mode" >>= mode))
  | "read" => return .obs (.read (← nat json "from") (← nat json "max"))
  | kind => throw s!"unknown operation: {kind}"

private def view (json : Json) : Except String View :=
  return {
    head := ← nat json "head"
    floor := ← nat json "floor"
    epoch := ← field json "epoch" >>= nullable Json.getNat?
    tenure := ← field json "tenure" >>= nullable tenure
    mine := ← boolField json "mine"
    ended := ← boolField json "ended"
    retainedBytes := ← field json "retained_bytes" >>= nullable Json.getNat? }

private def page (json : Json) : Except String Page := do
  let records ← field json "records" >>= items (fun record => do
    let values ← record.getArr?
    match values.toList with
    | [position, bytes] => return (← position.getNat?, ← items byte bytes)
    | _ => throw "page record must be [lsn, bytes]")
  return ⟨← nat json "head", ← nat json "floor", ← boolField json "ended", records⟩

private def response (json : Json) : Except String Response := do
  match ← tag json "kind" with
  | "unit" => return .ok .unit
  | "stream" => return .ok (.stream (← nat json "stream"))
  | "position" => return .ok (.position (← nat json "lsn"))
  | "view" => return .ok (.view (← view json))
  | "page" => return .ok (.page (← page json))
  | "fenced" => return .err (.fenced (← nat json "current") (← field json "tenure" >>= tenure))
  | "active" => return .err (.active (← nat json "quiet_ms"))
  | "conflict" => return .err (.conflict (← nat json "head"))
  | "trimmed" => return .err (.trimmed (← nat json "floor"))
  | "too_large" => return .err (.tooLarge (← nat json "max"))
  | "full" => return .err .full
  | "unauthorized" => return .err .unauthorized
  | "not_found" => return .err .notFound
  | "ended" => return .err (.ended (← nat json "size"))
  | "unavailable" => return .err .unavailable
  | "corrupted" => return .err .corrupted
  | kind => throw s!"unknown response: {kind}"

private def call (json : Json) : Except String Call :=
  return ⟨← field json "session" >>= session, ← nat json "invocation", ← nat json "response",
    ← field json "op" >>= op, ← field json "result" >>= response⟩

private def checkLine (line : String) : Except String Bool := do
  let json ← Json.parse line
  let version ← nat json "version"
  if version != 1 then throw s!"unsupported history format version: {version}"
  let stream ← nat json "stream"
  let bounds ← field json "limits" >>= limits
  let history ← field json "calls" >>= items call
  if !history.all (fun c => match c.op with
    | .mut (.create address) => address == stream
    | _ => true) then
    throw "create address does not match the history stream"
  return check bounds history

def main : IO UInt32 := do
  let input ← IO.getStdin
  let output ← IO.getStdout
  let mut failed := false
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    if line.trimAscii.isEmpty then continue
    let result := match checkLine line with
      | .ok accepted => Json.mkObj [("accepted", toJson accepted)]
      | .error error => Json.mkObj [("error", toJson error)]
    if (result.getObjVal? "error").isOk then failed := true
    output.putStrLn result.compress
  return if failed then 1 else 0
