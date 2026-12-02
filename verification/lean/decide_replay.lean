import Lean.Data.Json
import Logkeeper.Takeover.Decide

open Lean Logkeeper.Kernel Logkeeper.Takeover

private def field (json : Json) (name : String) (parse : Json → Except String α) : Except String α :=
  (json.getObjVal? name >>= parse).mapError fun error => s!"{name}: {error}"

private def parseOptional (parse : Json → Except String α) : Json → Except String (Option α)
  | .null => .ok none
  | json => some <$> parse json

private def many (parse : Json → Except String α) (json : Json) : Except String (List α) := do
  (← json.getArr?).toList.mapM parse

private def parseMember (json : Json) : Except String (Member × Zone) := do
  let keeper ← field json "keeper" Json.getNat?
  let key ← field json "key" Json.getNat?
  let zone ← field json "zone" Json.getNat?
  return (⟨keeper, key⟩, zone)

private def parseStatus (json : Json) : Except String MemberStatus := do
  match ← field json "kind" Json.getStr? with
  | "healthy" => return .healthy
  | "silent" => return .silent (← field json "for_ms" Json.getNat?)
  | "not_found" => return .notFound
  | "retired" => return .retired
  | "rekeyed" => return .rekeyed
  | other => throw s!"invalid member status {other}"

private def parseProbeView (json : Json) : Except String ProbeView := do
  return ⟨← field json "promised_epoch" (parseOptional Json.getNat?), ← field json "idle_ms" Json.getNat?⟩

private def parseProbe (json : Json) : Except String Probe := do
  return ⟨← field json "keeper" Json.getNat?, ← field json "view" (parseOptional parseProbeView)⟩

private def parseOutcome (json : Json) : Except String SealOutcome := do
  match ← field json "kind" Json.getStr? with
  | "ok" => return .ok
  | "fenced" => return .fenced
  | "active" => return .active
  | "unavailable" => return .unavailable
  | "unauthorized" => return .unauthorized
  | other => throw s!"invalid seal outcome {other}"

private def parseObservation (json : Json) : Except String Observation := do
  return {
    governing := ← field json "governing" (many parseMember)
    status := ← field json "status" (many parseStatus)
    probes := ← field json "probes" (many parseProbe)
    enrolled := ← field json "enrolled" (many parseMember)
    unavailable := ← field json "unavailable" (many Json.getNat?)
    spare := ← field json "spare" (parseOptional Json.getNat?)
    orphans := ← field json "orphans" (many Json.getNat?)
    quietMs := ← field json "quiet_ms" Json.getNat?
    attempt := ← field json "attempt" (parseOptional fun attempt => do
      return (← field attempt "epoch" Json.getNat?, ← field attempt "proposal" Json.getNat?))
    last := ← field json "last" (parseOptional parseOutcome)
  }

private def tagged (kind : String) (extra : List (String × Json) := []) : Json :=
  Json.mkObj (("kind", toJson kind) :: extra)

private def encodeDue : Due → Json
  | .lost slot => tagged "lost" [("slot", toJson slot)]
  | .rotate slot => tagged "rotate" [("slot", toJson slot)]

private def encodeDecision : Decision → Json
  | .healthy => tagged "healthy"
  | .discard keepers => tagged "discard" [("keepers", toJson keepers)]
  | .active => tagged "active"
  | .unknown => tagged "unknown"
  | .degraded => tagged "degraded"
  | .lost => tagged "lost"
  | .failed => tagged "failed"
  | .seal epoch => tagged "seal" [("epoch", toJson epoch)]
  | .retrySame => tagged "retry_same"
  | .reconfigure cause keeper => tagged "reconfigure" [("cause", encodeDue cause), ("keeper", toJson keeper)]

private def replay (line : String) : Except String Json := do
  let row ← Json.parse line
  let obs ← field row "observation" parseObservation
  let timeout ← field row "lane_timeout_ms" Json.getNat?
  let retries ← field row "retries_left" Json.getNat?
  let expected ← row.getObjVal? "decision"
  let actual := encodeDecision (Decide.decide obs timeout retries)
  unless expected == actual do
    throw s!"recorded {expected.compress}, Lean returned {actual.compress}"
  return actual

private def checkInput (input : IO.FS.Stream) : IO UInt32 := do
  let mut count := 0
  repeat
    let row ← input.getLine
    if row.isEmpty then break
    let line := count + 1
    match replay row with
    | .error message =>
      IO.eprintln s!"line {line}: {message}"
      return 1
    | .ok _ => count := line
  if count = 0 then
    IO.eprintln "no repair decisions supplied"
    return 1
  IO.println s!"{count} repair decisions matched"
  return 0

def main : List String → IO UInt32
  | [] => do checkInput (← IO.getStdin)
  | [path] => do checkInput (IO.FS.Stream.ofHandle (← IO.FS.Handle.mk path .read))
  | _ => do
    IO.eprintln "usage: decide_replay [TRACE.jsonl]"
    return 2
