#!/usr/bin/env python3
"""Reject one protocol mutation at the Lean property that depends on it."""

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import subprocess
import tempfile


KERNEL = Path(__file__).resolve().parent
LEAN = KERNEL.parents[1]
MODULES = (
    "Entry", "Quorum", "Keeper", "System", "Acceptor", "Prefix",
    "Outcome", "Holder", "Observe", "Seal", "Laws", "Interface", "TraceCheck",
)
MACHINE_MODULES = frozenset(("Outcome", "Holder", "Observe", "Seal"))

WITNESSES = r"""
namespace Logkeeper.Kernel.ControlWitness

private instance : PayloadSize Nat := ⟨fun _ => 1⟩

private def b : Ballot := ⟨1, 0, 0, .writer⟩
private def ensemble : Ensemble := [(⟨1, 11⟩, 0), (⟨2, 22⟩, 0), (⟨3, 33⟩, 1)]
private def g : Genesis := ⟨0, 0, 0, 0, ⟨3, 1, 10, 4, 8⟩, ensemble⟩

theorem zone_bound_for_three_voters : ¬DomainOK ensemble 1 := by decide

private def destination : Holder.Destination := ⟨0, ⟨4, 44⟩, 2, 0⟩

private def holding : Holder.State Nat :=
  { Holder.ofSeed g b [.link (.seal 1 0 0 .writer)] 0 1 with
    moving := .holding destination
    lanes := fun _ => { flight := some (7, ⟨0, 1, 0, 1⟩) } }

private def promises : Holder.Effect Nat → Bool
  | .send _ _ (.promise _ _) => true
  | _ => false

theorem move_expiry_sends_no_promise :
    ((Holder.advance holding (.expired 7 4)).2.any promises) = false := by decide

theorem closed_holder_sends_nothing (state : Holder.State Nat) (keeper limit : Nat)
    (closed : state.closed = true) : (Holder.drive state keeper limit).2 = [] := by
  simp [Holder.drive, closed]

theorem observe_keeps_discovered_ensembles (state : Observe.State) :
    Observe.required state = namedEnsembles state.genesis state.known state.discovered := rfl

end Logkeeper.Kernel.ControlWitness
"""


@dataclass(frozen=True)
class Control:
    ident: str
    law: str
    source: str
    before: str
    after: str
    rejection: str
    occurrence: int = 0


CONTROLS = (
    Control("NA1", "KL1", "Entry",
            "| some (.link (.reconfigure ..)) => [before, gov g log (i + 1)]",
            "| some (.link (.reconfigure ..)) => [before]", "governing_voters"),
    Control("NA2", "KL16", "Entry",
            "(ensemble.countP (fun item => item.2 == zone)) ≤ f",
            "(ensemble.countP (fun item => item.2 == zone)) ≤ f + 1",
            "zone_bound_for_three_voters"),
    Control("NA3", "KL17", "Entry", "| .record _ => (endSize (links history)).isNone",
            "| .record _ => true", "next_after_end"),
    Control("NA4", "KL5", "Entry", "(synced.map Ballot.epoch, len)",
            "(synced.map (fun _ => 0), len)", "winner_of_overlap"),
    Control("NK1", "KL8", "Keeper", "prev.epoch < b.epoch) = true",
            "prev.epoch ≤ b.epoch) = true", "fence_epoch"),
    Control("NK2", "KL7", "Keeper", "else if state.promised ≠ some b then",
            "else if state.promised.map (fun p => (p.epoch, p.identity)) ≠ some (b.epoch, b.identity) then",
            "step_changes", occurrence=1),
    Control("NK3", "KK7", "Keeper", "  | _, .absent | _, .gone => reply life .gone",
            "  | .promise _ _, .gone | .promise _ _, .departed _ => reply life (.promised none 0 0 1)\n"
            "  | _, .absent | _, .gone => reply life .gone", "no_vote_without_life"),
    Control("NK4", "KL3", "Keeper",
            "start ≤ state.cut ∧ (kept ++ entries).take state.cut = committedLog state",
            "start ≤ state.cut", "plan_preserves_cut"),
    Control("NK11", "KK17", "Keeper",
            "if ¬Authorized ctx b then reply (.live state) .unauthorized",
            "if ¬RoleAllows ctx.class b.tenure then reply (.live state) .unauthorized",
            "step_changes", occurrence=2),
    Control("NK14", "KK18", "Keeper",
            "else if ctx.keeper ∈ keeperIds (gov state.genesis state.log state.log.length) then",
            "else if False then", "step_changes"),
    Control("NK15", "KL24", "Keeper",
            "if role = .learn ∨ ctx.member ∈ members genesis.members then",
            "if True then", "join_rules"),
    Control("NS1", "KL18", "Seal",
            "Outcome.quorate (required state) (fun keeper => votes state keeper == some .ok)",
            "Outcome.quorate (required state |>.take 1) (fun keeper => votes state keeper == some .ok)",
            "seal_needs_majorities"),
    Control("NS2", "KL9b", "Seal",
            "      ({ state with phase := .done }, [.complete result])\n    else (state, [])",
            "      ({ state with phase := .done }, [.complete result, .complete (.fenced state.ballot)])\n"
            "    else (state, [])",
            "fence_only_in_recovery"),
    Control("NS3", "KL11", "Holder",
            "else ({ state with waiting := state.waiting ++ [(ticket, .reseal (chosen state) state.nextRpc)] }, [])",
            "else ({ state with issued := [], waiting := state.waiting ++ [(ticket, .reseal (chosen state) state.nextRpc)] }, [])",
            "own_reseal_preserves_ballot_and_issued"),
    Control("NH1", "KL1", "Holder",
            "(List.range state.issued.length).drop state.inheritedCut).takeWhile",
            "(List.range state.issued.length).drop state.inheritedCut).filter",
            "chosen_covers_entry"),
    Control("NH2", "KL15b", "Holder",
            "if barrierReady state destination && moveAdmissible state destination && !state.closed then",
            "if moveAdmissible state destination && !state.closed then", "barrier_waits"),
    Control("NH3", "KL19a", "Holder",
            "({ state with moving := .idle }, [.moveDone .unavailable])",
            "({ state with moving := .idle },\n"
            "   [.moveDone .unavailable, .send state.nextRpc 0 (.promise state.ballot .none)])",
            "move_expiry_sends_no_promise"),
    Control("NH4", "Inv", "Holder",
            "if state.closed || lane.flight.isSome || lane.promiseFlight.isSome || lane.needsPromise ||\n"
            "      !participating state keeper then",
            "if lane.flight.isSome || lane.promiseFlight.isSome || lane.needsPromise ||\n"
            "      !participating state keeper then", "closed_holder_sends_nothing"),
    Control("NB1", "KL21", "Observe",
            "namedEnsembles state.genesis state.known state.discovered",
            "namedEnsembles state.genesis state.known []", "observe_keeps_discovered_ensembles"),
    Control("REKEY", "KL15", "Keeper",
            "else if ctx.keeper ∈ keeperIds (gov state.genesis state.log state.log.length) then",
            "else if ctx.member ∈ members (gov state.genesis state.log state.log.length) then",
            "rekey_keeps_physical_copy"),
    Control("SEED", "KL1", "Keeper",
            "synced := if installsSeal plan b then some b else none",
            "synced := some b", "partial_seed_preserves_chosen"),
    Control("FLOOR", "KK20", "Keeper",
            "max s.floor floor ≤ head (install s b plan cut floor) + 1",
            "head (install s b plan cut floor) ≤ head (install s b plan cut floor)",
            "accepted_floor_bounds"),
    Control("BALLOT", "KK6", "Keeper",
            "decide (epoch ≠ b.epoch) || link.isSeal b",
            "decide (epoch ≠ b.epoch) || true", "accepted_link_admits_ballot"),
    Control("WRITER_GUARD", "U3", "Keeper",
            "| .writer, .quiet ms => ms ≤ idleMs ∨ quietMs ≤ idleMs",
            "| .writer, .quiet ms => ms ≤ idleMs", "writer_guard_uses_request_or_genesis_duration"),
    Control("WRITER_ACTIVE", "J16", "Keeper",
            "| .writer, .quiet ms => .active ms",
            "| .writer, .quiet _ => .busy", "writer_promise_active_iff"),
    Control("JOINT_HEAD", "KL21", "Observe",
            "    coversObservedFrontier state sample", "    true",
            "overlapping_heads_wait_for_joint_frontier"),
    Control("LOCATE_HEAD", "KL21", "Observe",
            "observedCut := max previous.observedCut next.observedCut\n"
            "    observedFloor := previous.observedFloor",
            "observedCut := next.observedCut\n    observedFloor := next.observedFloor",
            "locate_retains_head_and_floor"),
    Control("MOVE_TRIM_FLOOR", "KL19", "Holder",
            "dispatchedTrimFloor := max state.dispatchedTrimFloor (through + 1)",
            "dispatchedTrimFloor := max state.dispatchedTrimFloor (min 1 (through + 1))",
            "move_carries_dispatched_trim_without_receipts"),
)

DECLARATION = re.compile(r"^(?:(?:private|protected) )?(?:theorem|def|abbrev|structure|inductive)\s+(\S+)")


def mutate(source, control):
    matches = tuple(re.finditer(re.escape(control.before), source))
    if not matches or (not control.occurrence and len(matches) != 1):
        raise SystemExit(f"{control.ident}: expected exactly one matching source fragment")
    index = max(0, control.occurrence - 1)
    if index >= len(matches):
        raise SystemExit(f"{control.ident}: requested source occurrence is missing")
    match = matches[index]
    return source[:match.start()] + control.after + source[match.end():]


def program(sources, control=None):
    text = ["import Std"]
    origins = [("", "")]
    for module, raw in sources.items():
        name = ""
        if control is not None and module == control.source:
            raw = mutate(raw, control)
        for line in raw.splitlines():
            if line.startswith("import "):
                continue
            if declaration := DECLARATION.match(line):
                name = declaration[1]
            text.append(line)
            origins.append((module, name))
    return "\n".join(text) + "\n", origins


def errors(lean, path, source):
    path.write_text(source)
    checked = subprocess.run(
        (str(lean), "--json", str(path)), cwd=LEAN, text=True, capture_output=True, timeout=120,
        check=False,
    )
    diagnostics = []
    for line in checked.stdout.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("severity") == "error":
            diagnostics.append((event["pos"]["line"], event["data"]))
    if checked.returncode and not diagnostics:
        raise SystemExit(f"Lean failed before elaboration:\n{checked.stdout}{checked.stderr}")
    return diagnostics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lean", type=Path, default=Path.home() / ".elan/bin/lean")
    parser.add_argument("--machine-source", type=Path, default=KERNEL)
    parser.add_argument("--control", action="append", choices=[control.ident for control in CONTROLS])
    args = parser.parse_args()
    sources = {}
    for module in MODULES:
        root = args.machine_source if module in MACHINE_MODULES else KERNEL
        sources[module] = (root / f"{module}.lean").read_text()
    sources["ControlWitness"] = WITNESSES
    with tempfile.TemporaryDirectory(prefix="logkeeper-kernel-controls.") as scratch:
        file = Path(scratch) / "Controls.lean"
        baseline, _ = program(sources)
        if diagnostics := errors(args.lean, file, baseline):
            raise SystemExit(f"baseline failed:\n{diagnostics}")
        for control in CONTROLS:
            if args.control and control.ident not in args.control:
                continue
            source, origins = program(sources, control)
            diagnostics = errors(args.lean, file, source)
            for line, _ in diagnostics:
                if origins[line - 1][1] == control.rejection:
                    print(f"{control.ident} rejected at {control.law} ({control.rejection})", flush=True)
                    break
            else:
                found = [(origins[line - 1], data) for line, data in diagnostics]
                raise SystemExit(f"{control.ident}: expected failure at {control.rejection}; got {found}")


if __name__ == "__main__":
    main()
